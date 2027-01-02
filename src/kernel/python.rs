// ─── MicroPython FFI path (feature = "micropython") ─────────────────────────
//
// When the `micropython` Cargo feature is enabled the built-in interpreter is
// replaced by a real MicroPython runtime (see micropython_port/ and build.rs).
// The old hand-rolled interpreter remains available as the default fallback.

use core::fmt::Write as _;
static PY_LAST_SCRIPT_FAILED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

pub fn clear_last_script_status() {
    PY_LAST_SCRIPT_FAILED.store(false, core::sync::atomic::Ordering::Release);
}

pub fn mark_last_script_failed() {
    PY_LAST_SCRIPT_FAILED.store(true, core::sync::atomic::Ordering::Release);
}

/// `svc_policy::StopReason` of the last script that ran.
static LAST_STOP: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Forget how earlier scripts ended, before a launch that may be refused.
pub fn clear_last_end() {
    LAST_STOP.store(0, core::sync::atomic::Ordering::Release);
    PY_LAST_SCRIPT_FAILED.store(false, core::sync::atomic::Ordering::Release);
}

/// How the last script ended.  Ctrl-C is a person closing it, not a crash.
pub fn last_end() -> crate::kernel::startup_conf::End {
    use crate::kernel::startup_conf::End;
    use crate::kernel::svc_policy::StopReason;
    let stop = LAST_STOP.load(core::sync::atomic::Ordering::Acquire);
    if stop == StopReason::Hang as u8 {
        End::Hang
    } else if stop == StopReason::CtrlC as u8 || !last_script_failed() {
        End::Exit
    } else {
        End::Crash
    }
}

pub fn last_script_failed() -> bool {
    PY_LAST_SCRIPT_FAILED.load(core::sync::atomic::Ordering::Acquire)
}

/// The authenticated `user_id` bound to the currently active `MicroPython`
/// sandbox session, or `u32::MAX` when there is no live authenticated
/// session (and unconditionally when the `micropython` feature is off).
///
/// PHI-bearing FFI entry points MUST derive the acting user from THIS,
/// never from a caller-supplied argument — a sandboxed script controls its
/// own arguments, so trusting a caller-passed `user_id` lets one script
/// read or mutate another user's namespace.  Mirrors the binding the
/// `nexusai_medimg_*` / `nexusai_fs_*` FFIs already use.
/// Script origin (2026-11-04, I2C/SPI app access spec "Agent access"): true
/// while the running Python was written or launched by the agent control
/// plane (synthesized scripts, LLM tool calls, plan steps, the GUI-session
/// command bridge) rather than typed by the operator.  `hw_bus_ffi` reads it
/// to apply the autonomy-tier split (open/read = Staged, write/SPI = Full)
/// to agent scripts only; operator-run scripts are not autonomy-gated.
/// Kernel-set only (no FFI writes it), so a script cannot clear its own
/// origin.  Default false; set through [`agent_origin_scope`] so every exit
/// path restores it.  Lives outside `mp_ffi` so cli.rs can scope it on
/// builds without `MicroPython` too.
static SCRIPT_ORIGIN_AGENT: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Mark the current execution as agent-origin (`true`) or operator-origin.
/// Prefer [`agent_origin_scope`]; this raw setter exists for symmetry with
/// `sandbox_set_active_user_id` and for the guard itself.
pub fn sandbox_set_script_origin(agent: bool) {
    SCRIPT_ORIGIN_AGENT.store(agent, core::sync::atomic::Ordering::Release);
}

/// Is the running script agent-origin?  See [`SCRIPT_ORIGIN_AGENT`].
pub fn script_origin_is_agent() -> bool {
    SCRIPT_ORIGIN_AGENT.load(core::sync::atomic::Ordering::Acquire)
}

/// RAII scope for agent-origin execution.  Restores the PREVIOUS value on
/// drop (not plain false): the GUI-session bridge runs inside an
/// agent-synthesized script, so a nested scope must not clear the outer
/// one's origin when it returns.  At top level previous == false.
#[must_use = "the origin is reset when the guard drops"]
pub struct AgentOriginGuard {
    prev: bool,
    /// Taint the background-GUI poll when this (top-level) scope ends.
    taints: bool,
}

/// Agent-origin scope.  When the OUTERMOST one ends it taints the
/// background-GUI poll ([`bg_taint`]): the agent may have left an app or a
/// handler behind that the poll runs later.
pub fn agent_origin_scope() -> AgentOriginGuard {
    let prev = script_origin_is_agent();
    sandbox_set_script_origin(true);
    AgentOriginGuard {
        prev,
        taints: !prev,
    }
}

/// Scope with an explicit origin and no taint side effect (the
/// background-GUI poll replays [`bg_taint`]).
pub fn origin_scope(agent: bool) -> AgentOriginGuard {
    let prev = script_origin_is_agent();
    sandbox_set_script_origin(agent);
    AgentOriginGuard {
        prev,
        taints: false,
    }
}

/// Remote origin (2027-01-01, security review of `cv2.detect_on`): true
/// while the console line being executed came from a session that is not
/// the local console (SSH).  Kernel-set only, by `cli.rs execute_command`
/// through [`remote_origin_scope`]; a native whose console verb is
/// local-console-only reads it.  A background GUI app a remote line started
/// keeps it in its later polls ([`bg_remote_taint`]).
static SCRIPT_ORIGIN_REMOTE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Did the running line come from a remote session?
pub fn script_origin_is_remote() -> bool {
    SCRIPT_ORIGIN_REMOTE.load(core::sync::atomic::Ordering::Acquire)
}

/// Restores the previous remote-origin value on drop.
#[must_use = "the origin is reset when the guard drops"]
pub struct RemoteOriginGuard(bool);

impl Drop for RemoteOriginGuard {
    fn drop(&mut self) {
        SCRIPT_ORIGIN_REMOTE.store(self.0, core::sync::atomic::Ordering::Release);
    }
}

/// Scope of one console line: `remote` = not typed at the local console.
pub fn remote_origin_scope(remote: bool) -> RemoteOriginGuard {
    let prev = script_origin_is_remote();
    SCRIPT_ORIGIN_REMOTE.store(remote, core::sync::atomic::Ordering::Release);
    RemoteOriginGuard(prev)
}

/// A background GUI app was activated by a remote line: its polls, which the
/// local main loop runs, stay remote-origin (security review 2027-01-01).
/// Sticky like [`bg_taint`]: cleared only by a local deactivation that
/// leaves no background app.
static BG_REMOTE_TAINT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// A background GUI app is active / its keep-alive poll is the running exec
/// (mirrors for natives outside the interpreter glue).
static BG_APP_ACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static BG_POLL_RUNNING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn bg_remote_taint() -> bool {
    BG_REMOTE_TAINT.load(core::sync::atomic::Ordering::Acquire)
}

/// A Python exec ended.  One that ran for a remote line may have left a
/// handler in a background app (its own or a local one): the polls stay
/// remote-origin, like the agent taint.  The poll's own replay is not a new
/// remote exec.
pub fn bg_remote_exec_ended() {
    use core::sync::atomic::Ordering;
    if script_origin_is_remote() && !BG_POLL_RUNNING.load(Ordering::Acquire) {
        BG_REMOTE_TAINT.store(true, Ordering::Release);
    }
}

/// The interpreter was reset: nothing a remote line left is there any more.
pub fn bg_remote_reset() {
    BG_REMOTE_TAINT.store(false, core::sync::atomic::Ordering::Release);
}

/// `_gui.set_background_active` was called under the current origin.
pub fn bg_remote_note(active: bool, apps_left: u32) {
    use core::sync::atomic::Ordering;
    BG_APP_ACTIVE.store(active, Ordering::Release);
    let remote = script_origin_is_remote();
    if active && remote {
        BG_REMOTE_TAINT.store(true, Ordering::Release);
    } else if !active && !remote && apps_left == 0 {
        BG_REMOTE_TAINT.store(false, Ordering::Release);
    }
}

/// The running exec is a script beside a background GUI app, not that app's
/// own keep-alive poll: what it starts ends with it.
pub fn exec_is_beside_background_app() -> bool {
    use core::sync::atomic::Ordering;
    BG_APP_ACTIVE.load(Ordering::Acquire) && !BG_POLL_RUNNING.load(Ordering::Acquire)
}

pub fn set_bg_poll_running(on: bool) {
    BG_POLL_RUNNING.store(on, core::sync::atomic::Ordering::Release);
}

/// Background-GUI poll taint (fix round 2, 2026-11-04; state machine =
/// pure `hw_bus_policy::bg_taint_next`, host-tested).  An agent-launched or
/// agent-modified background app's handlers run later from `cli::poll` ->
/// `poll_background_gui`, after the launching scope has ended.  The poll
/// cannot tell whose handler it is stepping (`gui._background_apps[-1]` is
/// plain script data an agent can replace), so the taint is sticky: set
/// whenever an outermost agent scope ends or an agent script activates a
/// background app, and cleared ONLY by an operator-origin
/// `set_background_active(0)` that reports no background app left.  An
/// operator activation never downgrades it.
static BG_AGENT_TAINT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Apply one event (single-core cooperative callers; load+store is fine).
pub fn bg_taint_apply(ev: crate::kernel::hw_bus_policy::BgEvent) {
    use core::sync::atomic::Ordering;
    let next =
        crate::kernel::hw_bus_policy::bg_taint_next(BG_AGENT_TAINT.load(Ordering::Acquire), ev);
    BG_AGENT_TAINT.store(next, Ordering::Release);
}

/// Does the keep-alive poll run agent-origin?
pub fn bg_taint() -> bool {
    BG_AGENT_TAINT.load(core::sync::atomic::Ordering::Acquire)
}

impl Drop for AgentOriginGuard {
    fn drop(&mut self) {
        sandbox_set_script_origin(self.prev);
        if self.taints {
            bg_taint_apply(crate::kernel::hw_bus_policy::BgEvent::AgentScopeEnded);
        }
    }
}

pub fn sandbox_active_user_id() -> u32 {
    #[cfg(feature = "micropython")]
    {
        mp_ffi::sandbox_active_user_id()
    }
    #[cfg(not(feature = "micropython"))]
    {
        u32::MAX
    }
}

#[cfg(feature = "micropython")]
// pub(crate) since 2026-11-03: the NXUI engine (`ui_engine`) calls the `_gui`
// painters, input and fs FFIs directly so its windows share their look and
// their sandbox/ACL/audit gates.
pub(crate) mod mp_ffi {
    use crate::drivers;
    use alloc::format;
    use alloc::string::String;
    use core::slice;
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

    use crate::kernel::script_marks::ResetProblem;

    /// Rest of a multi-byte key `nexusai_uart_read_byte` hands out byte by byte.
    static mut KB_BUF: [u8; 4] = [0u8; 4];
    static mut KB_LEN: usize = 0;
    static mut KB_POS: usize = 0;
    /// Placement and mode of the last frame `nexusai_display_frame_fit` drew.
    static FIT_LAST_PLACE: AtomicU64 = AtomicU64::new(0);
    static FIT_LAST_GEN: AtomicUsize = AtomicUsize::new(usize::MAX);

    /// Overwrite pixels before their memory is freed.
    fn forget_pixels(px: &mut [u32]) {
        px.fill(0);
        // Keeps the stores: the compiler may drop them before a free.
        core::hint::black_box(px.as_ptr());
    }

    /// Kernel side of `reset_interpreter` (2026-12-24): what scripts keep
    /// outside the interpreter's own memory.  The caller holds the exec slot,
    /// so no script and no keep-alive poll runs.
    ///
    /// Cleared, in this order: the signed-in user and session token; the
    /// background app (its flag, the agent taint of its handlers, the bus
    /// handles and the do-not-interrupt mark `end_exec` keeps for it); medical
    /// message channels; webhooks; the inference precision; Bluetooth links a
    /// script made; a script's access point name, USB camera choice and
    /// builtin theme, for which the operator's come back (the data connection
    /// is closed only when a script had changed the name; one a script opened
    /// over the operator's stays); the camera: the operator's comes back with
    /// its own source, size and rate, one only a script opened is closed; queued
    /// speech, a running recording and playback; what a script put into the search index (when it had emptied
    /// or reloaded the whole index: see `rag::forget_script_chunks` for what
    /// the operator loses); NXUI windows with the words of live drawings; an
    /// open frame, the drawing display, the pointer and the hardware bar;
    /// native GUI caches (hit test, widget and scene pixels, colours, present
    /// rectangles) and what `_gui` set in the window manager; the picture on a
    /// second screen; GL
    /// contexts; video streams with their frames; medical images, graphs,
    /// `OpenVINO` / ONNX models and tensors; rest of a pressed key; last
    /// placement of a fitted frame.
    ///
    /// Kept.  The question for each: can a script with the common capability
    /// set change it, and does it change what a later script's own code does
    /// or where its data goes?  Twice yes belongs in the list above.
    /// - Not a script's to change: sandbox switch, quota and app id (the
    ///   launcher sets them), the agent-origin mark of the CURRENT call, the
    ///   operator's poll switch and autostop budget; firewall (armed by the
    ///   operator only); LLM host, Wi-Fi network and agent settings (need
    ///   `RbacChange`, which console scripts do not hold); an operator's open
    ///   camera (`detect app` opens it before the app starts), Bluetooth link.
    /// - A script can change it, but it decides neither: the audio volume (how
    ///   loud the device is; speech sets its own); screen mode, second-screen
    ///   mode, camera fit / follow / direct (how a picture is shown); Wi-Fi
    ///   mode, Wi-Fi and cellular off (a later send fails or takes the other
    ///   link this device already has; joining a network needs `RbacChange`).
    /// - Files, or stores a script asks for by name, under their own access
    ///   rules: `/sandbox`, memories, skills, genesis environments, the SAVED
    ///   search index, received patient data.
    ///
    /// A new static a script can fill belongs in one of the two lists.
    ///
    /// The answer is empty when all of it is done.  Else the reset failed and
    /// the next one tries again: another core still works on a script's
    /// pictures or words after a bounded wait, so they were not overwritten,
    /// or a Bluetooth link or connection attempt of a script did not end.
    #[must_use]
    pub(super) fn drop_script_state() -> alloc::vec::Vec<ResetProblem> {
        let mut problems = alloc::vec::Vec::new();
        sandbox_clear_active_user_id();
        sandbox_clear_active_session_token();
        BG_GUI_APP_ACTIVE.store(false, Ordering::Release);
        // No handler of the old apps is left, whoever planted it.
        super::BG_AGENT_TAINT.store(false, Ordering::Release);
        crate::kernel::hw_bus_ffi::close_all();
        crate::kernel::html_ffi::drop_all();
        crate::kernel::live_content::set_do_not_interrupt(false);
        crate::kernel::med_chan_svc::close_all_for_script_exit();
        // SAFETY: kernel-only accessor on the single console path.
        unsafe { crate::kernel::webhook::webhook_manager_mut() }.clear();
        crate::kernel::onnx::set_inference_precision(crate::drivers::npu::TensorPrecision::DEFAULT);
        problems.extend(crate::kernel::bt_ffi::forget_script_links());
        super::bg_remote_reset();
        // Detection an app started ends with it (2027-01-01); a busy
        // detector is tried again at the next script end.
        let _ = crate::kernel::img_ffi::script_detect_stop();
        #[cfg(any(
            feature = "modem-quectel",
            feature = "modem-simcom",
            feature = "modem-generic-at"
        ))]
        crate::drivers::cellular_modem::forget_script_apn();
        crate::drivers::camera::undo_script_camera();
        if crate::kernel::rag::forget_script_chunks() {
            // A script had emptied or replaced the whole index.
            let _ = crate::kernel::rag::load_index();
            let _ = crate::kernel::handbook::ensure_indexed();
        }
        if !crate::kernel::ui_engine::close_all() {
            problems.push(ResetProblem::Drawing);
        }
        // SAFETY: FFI bodies without pointer arguments, called on the console
        // path like the script would; the statics below are owned by it.
        unsafe {
            // Whatever `nexusai_audio_state` says: it is a constant 0 with the
            // 5B's codec, and a microphone left open is the worst thing to
            // miss.  Each stop refuses when there is nothing to stop.
            #[cfg(feature = "codec-es8388")]
            crate::drivers::audio_es8388::live_stop();
            let _ = nexusai_audio_record_stop();
            let _ = nexusai_audio_play_stop();
            nexusai_gui_cursor_overlay_clear();
            auto_pointer_end_exec();
            let _ = nexusai_gui_hwbar_off();
            crate::drivers::vga::drop_open_frames();
            crate::drivers::vga::set_active_display(0);
            GUI_FRAME_PRESENTED.store(false, Ordering::Release);
            FRAME_RECT_COUNT = 0;
            HITTEST = alloc::vec::Vec::new();
            for e in &mut *core::ptr::addr_of_mut!(WIDGET_CACHE) {
                forget_pixels(&mut e.data);
            }
            WIDGET_CACHE = alloc::vec::Vec::new();
            if let Some(px) = &mut *core::ptr::addr_of_mut!(SCENE_CACHE) {
                forget_pixels(px);
            }
            SCENE_CACHE = None;
            SCENE_CACHE_W = 0;
            SCENE_CACHE_H = 0;
            GUI_THEME = [0; 32];
            KB_BUF = [0; 4];
            KB_LEN = 0;
            KB_POS = 0;
        }
        FIT_LAST_PLACE.store(0, Ordering::Relaxed);
        FIT_LAST_GEN.store(usize::MAX, Ordering::Relaxed);
        crate::kernel::wm::forget_script_state();
        if let Ok((_, w, h)) = crate::kernel::screen2::info() {
            let (w, h) = (w as i64, h as i64);
            if crate::kernel::screen2::fill_rect(0, 0, w, h, 0).is_ok() {
                let _ = crate::kernel::screen2::flip();
            }
        }
        // Both do nothing without a context.
        crate::kernel::render3d::gl_shutdown();
        crate::kernel::gles2::gl_shutdown();
        if !crate::kernel::video::stream_forget_all() {
            problems.push(ResetProblem::Video);
        }
        crate::kernel::medimg::registry_clear();
        for slot in GRAPH_TABLE.lock().iter_mut() {
            if let Some((_, reserved)) = slot.take() {
                sandbox_release_memory(reserved);
            }
        }
        crate::kernel::openvino::clear_all();
        crate::kernel::onnx::clear_all();
        problems
    }

    const SANDBOX_STORAGE_ROOT: &str = "/sandbox";
    const SANDBOX_DEFAULT_MEMORY_LIMIT_BYTES: usize = 8 * 1024 * 1024;
    const SANDBOX_APP_ID_MAX: usize = 24;

    static SANDBOX_ENABLED: AtomicBool = AtomicBool::new(false);
    static SHA256_DIAG_EMITTED: AtomicUsize = AtomicUsize::new(0);
    static SANDBOX_MEMORY_LIMIT_BYTES: AtomicUsize =
        AtomicUsize::new(SANDBOX_DEFAULT_MEMORY_LIMIT_BYTES);
    static SANDBOX_MEMORY_USED_BYTES: AtomicUsize = AtomicUsize::new(0);
    static SANDBOX_ACTIVE_APP_ID_LEN: AtomicUsize = AtomicUsize::new(0);
    static mut SANDBOX_ACTIVE_APP_ID: [u8; SANDBOX_APP_ID_MAX] = [0; SANDBOX_APP_ID_MAX];

    /// The authenticated user_id for the currently active Python sandbox session.
    /// u32::MAX means "no authenticated user" (anonymous/unauthenticated).
    static SANDBOX_ACTIVE_USER_ID: core::sync::atomic::AtomicU32 =
        core::sync::atomic::AtomicU32::new(u32::MAX);

    /// Read the active sandbox session's authenticated user_id.  Exposed to
    /// the crate via `super::sandbox_active_user_id` so PHI FFIs that live
    /// outside this module (e.g. `kernel::ai_memory`) can bind to the
    /// session user instead of a caller-supplied argument.
    pub(super) fn sandbox_active_user_id() -> u32 {
        SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire)
    }

    /// 16-byte opaque session token bound to the active Python sandbox
    /// session.  Mutated under `SANDBOX_ACTIVE_SESSION_LOCK`; read with
    /// the same lock.  All-zero means "no live session token" — the
    /// step-up gate in `nexusai_check_permission` rejects every step-up
    /// permission when the slot is zero.
    static mut SANDBOX_ACTIVE_SESSION_TOKEN: [u8; 16] = [0u8; 16];
    static SANDBOX_ACTIVE_SESSION_LOCK: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);

    #[inline]
    fn lock_session_token() {
        while SANDBOX_ACTIVE_SESSION_LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn unlock_session_token() {
        SANDBOX_ACTIVE_SESSION_LOCK.store(false, Ordering::Release);
    }

    /// Snapshot the active sandbox session token under the lock.  Returns
    /// `None` when the slot is the all-zero sentinel (no live session).
    fn sandbox_active_session_token() -> Option<[u8; 16]> {
        lock_session_token();
        // SAFETY: serialized by SANDBOX_ACTIVE_SESSION_LOCK.
        let tok = unsafe { SANDBOX_ACTIVE_SESSION_TOKEN };
        unlock_session_token();
        if tok == [0u8; 16] {
            None
        } else {
            Some(tok)
        }
    }

    /// Install the session token for the currently active sandbox.  Pass
    /// the all-zero token to clear.  Always returns under the lock.
    pub fn sandbox_set_active_session_token(token: &[u8; 16]) {
        lock_session_token();
        // SAFETY: serialized by SANDBOX_ACTIVE_SESSION_LOCK.
        unsafe {
            SANDBOX_ACTIVE_SESSION_TOKEN = *token;
        }
        unlock_session_token();
    }

    pub fn sandbox_clear_active_session_token() {
        lock_session_token();
        // SAFETY: serialized by SANDBOX_ACTIVE_SESSION_LOCK.
        unsafe {
            SANDBOX_ACTIVE_SESSION_TOKEN = [0u8; 16];
        }
        unlock_session_token();
    }

    #[derive(Copy, Clone)]
    pub struct SandboxStatus {
        pub enabled: bool,
        pub storage_root: &'static str,
        pub memory_limit_bytes: usize,
        pub memory_used_bytes: usize,
        pub active_app_id_len: usize,
        pub active_app_id: [u8; SANDBOX_APP_ID_MAX],
    }

    fn sandbox_path_allowed(path: &str) -> bool {
        if !SANDBOX_ENABLED.load(Ordering::Acquire) {
            return true;
        }
        if !path.starts_with('/') {
            sandbox_audit_violation(path, "sandbox: relative path denied");
            return false;
        }
        let app_len = SANDBOX_ACTIVE_APP_ID_LEN.load(Ordering::Acquire);
        if app_len == 0 {
            let ok = path == SANDBOX_STORAGE_ROOT || path.starts_with("/sandbox/");
            if !ok {
                sandbox_audit_violation(path, "sandbox: path outside /sandbox denied");
            }
            return ok;
        }

        if !path.starts_with("/sandbox/") {
            sandbox_audit_violation(path, "sandbox: path outside /sandbox denied");
            return false;
        }
        let app_start = SANDBOX_STORAGE_ROOT.len() + 1; // skip "/sandbox/"
                                                        // Path must be at least "/sandbox/<app>"
        if path.len() < app_start + app_len {
            sandbox_audit_violation(path, "sandbox: path too short for app scope");
            return false;
        }
        let app_slice = &path.as_bytes()[app_start..app_start + app_len];
        let app_match = unsafe { app_slice == &SANDBOX_ACTIVE_APP_ID[..app_len] };
        if !app_match {
            sandbox_audit_violation(path, "sandbox: path app mismatch");
            return false;
        }
        // Allow exact app root (/sandbox/app) or sub-paths (/sandbox/app/...)
        let remaining = path.len() - (app_start + app_len);
        if remaining == 0 {
            return true; // exact match: /sandbox/<app>
        }
        if path.as_bytes()[app_start + app_len] == b'/' {
            return true; // sub-path: /sandbox/<app>/...
        }
        sandbox_audit_violation(path, "sandbox: path app prefix mismatch");
        false
    }

    fn sandbox_audit_violation(_path: &str, msg: &'static str) {
        use crate::kernel::audit::AuditAction;
        crate::kernel::refusal_svc::refused(0, AuditAction::DataRead, msg, 0);
    }

    fn sandbox_try_reserve_memory(bytes: usize) -> bool {
        if !SANDBOX_ENABLED.load(Ordering::Acquire) {
            return true;
        }
        let limit = SANDBOX_MEMORY_LIMIT_BYTES.load(Ordering::Acquire);
        loop {
            let used = SANDBOX_MEMORY_USED_BYTES.load(Ordering::Acquire);
            let Some(next_used) = used.checked_add(bytes) else {
                sandbox_audit_violation("", "sandbox: memory alloc overflow");
                return false;
            };
            if next_used > limit {
                sandbox_audit_violation("", "sandbox: memory quota exceeded");
                return false;
            }
            if SANDBOX_MEMORY_USED_BYTES
                .compare_exchange(used, next_used, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }

    fn sandbox_release_memory(bytes: usize) {
        if !SANDBOX_ENABLED.load(Ordering::Acquire) {
            return;
        }
        let _ =
            SANDBOX_MEMORY_USED_BYTES.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                Some(used.saturating_sub(bytes))
            });
    }

    pub fn sandbox_set_enabled(enabled: bool) {
        SANDBOX_ENABLED.store(enabled, Ordering::Release);
    }

    pub fn sandbox_set_active_app_id(app_id: &str) -> bool {
        if app_id.is_empty() || app_id.len() > SANDBOX_APP_ID_MAX {
            return false;
        }
        if !app_id
            .as_bytes()
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        {
            return false;
        }
        let bytes = app_id.as_bytes();
        // Set length to 0 first so readers never observe a stale partial app_id
        // while the array is being updated (fixes TOCTOU race with interrupt readers).
        SANDBOX_ACTIVE_APP_ID_LEN.store(0, Ordering::Release);
        unsafe {
            SANDBOX_ACTIVE_APP_ID[..bytes.len()].copy_from_slice(bytes);
        }
        // Release ordering ensures the array write is visible before the length update.
        SANDBOX_ACTIVE_APP_ID_LEN.store(bytes.len(), Ordering::Release);
        true
    }

    pub fn sandbox_clear_active_app_id() {
        SANDBOX_ACTIVE_APP_ID_LEN.store(0, Ordering::Release);
    }

    /// Set the authenticated user_id for the active sandbox session.
    /// Call this after a successful login; call `sandbox_clear_active_user_id`
    /// on logout or session teardown.
    pub fn sandbox_set_active_user_id(user_id: u32) {
        SANDBOX_ACTIVE_USER_ID.store(user_id, Ordering::Release);
    }

    pub fn sandbox_clear_active_user_id() {
        SANDBOX_ACTIVE_USER_ID.store(u32::MAX, Ordering::Release);
    }

    pub fn sandbox_set_memory_limit_bytes(bytes: usize) {
        SANDBOX_MEMORY_LIMIT_BYTES.store(bytes, Ordering::Release);
    }

    pub fn sandbox_reset_usage() {
        // Drain any graphs left live by the outgoing session BEFORE zeroing
        // the counter: dropping each slot's Csr frees its heap, and no
        // `sandbox_release_memory` call is made here (the counter is about
        // to be zeroed wholesale) to avoid double-accounting. Otherwise a
        // leaked handle would (a) permanently starve the 16-slot table
        // across sessions and (b) let a new session's `free()` of an
        // inherited handle subtract the old reservation from its own
        // freshly-zeroed counter — an underflow-guarded but still
        // exploitable quota bypass.
        GRAPH_TABLE.lock().iter_mut().for_each(|slot| *slot = None);
        SANDBOX_MEMORY_USED_BYTES.store(0, Ordering::Release);
    }

    pub fn sandbox_status() -> SandboxStatus {
        let app_len = SANDBOX_ACTIVE_APP_ID_LEN.load(Ordering::Acquire);
        let mut app_id = [0u8; SANDBOX_APP_ID_MAX];
        if app_len > 0 {
            unsafe {
                app_id[..app_len].copy_from_slice(&SANDBOX_ACTIVE_APP_ID[..app_len]);
            }
        }
        SandboxStatus {
            enabled: SANDBOX_ENABLED.load(Ordering::Acquire),
            storage_root: SANDBOX_STORAGE_ROOT,
            memory_limit_bytes: SANDBOX_MEMORY_LIMIT_BYTES.load(Ordering::Acquire),
            memory_used_bytes: SANDBOX_MEMORY_USED_BYTES.load(Ordering::Acquire),
            active_app_id_len: app_len,
            active_app_id: app_id,
        }
    }

    // ── C symbols defined in micropython_port/nexusai_mp.c ────────────────────
    extern "C" {
        pub fn nexusai_micropython_init() -> i32;
        /// Fresh interpreter on the same memory (2026-12-24); 1 = ready, 0 =
        /// refused (a script is on the stack) or no memory.
        pub fn nexusai_micropython_reset() -> i32;
        /// The same, with the heap and the Python stack overwritten first.
        pub fn nexusai_micropython_wipe() -> i32;
        /// Hits of a byte string in the interpreter's memory (test verb).
        #[cfg(feature = "fault-injection")]
        pub fn nexusai_micropython_find(needle: *const u8, len: u32) -> u32;
        pub fn nexusai_micropython_exec(src: *const u8, src_len: u32) -> i32;
        pub fn nexusai_micropython_exec_single(src: *const u8, src_len: u32) -> i32;
        pub fn nexusai_micropython_exec_repl(src: *const u8, src_len: u32) -> i32;
        /// Accumulated multi-line REPL block (def/class/for/...):
        /// MP_PARSE_FILE_INPUT, no expression auto-print (2026-10-22).
        pub fn nexusai_micropython_exec_repl_block(src: *const u8, src_len: u32) -> i32;
        /// Arm GC-lock for the NEXT exec's mp_call_function_0 (and any imports
        /// it triggers).  Set before launching the agent GUI script so the
        /// 64 KiB-threshold collector can't free the live code_state mid-super()
        /// (the FAR=0x3860692651000408 / EC=0x25 fault in mp_execute_bytecode).
        pub fn nexusai_set_gc_lock_next_exec(v: i32);
        /// Returns 0 (no match), -1 (many printed), or n>0 (single suffix len).
        pub fn nexusai_micropython_complete(
            str_ptr: *const u8,
            len: u32,
            out_suffix: *mut *const u8,
        ) -> i32;
        /// Diagnostic: verify the GC-heap guard canaries. `where_label` is a
        /// NUL-terminated checkpoint name shown in any clobber report. Returns
        /// 1 if a guard band was clobbered, else 0.
        pub fn nexusai_gc_canary_check(where_label: *const u8) -> i32;
        /// GC stats for the Memory Agent.  Writes through any non-null pointer.
        /// Safe to call any time after `nexusai_micropython_init`; may return
        /// stale/zero values if called before the GC is initialised.
        pub fn nexusai_gc_info(
            total: *mut u64,
            used: *mut u64,
            freed: *mut u64,
            max_free: *mut u64,
        );
        /// Copy the last raised exception's TYPE NAME (e.g. "SyntaxError")
        /// into `out` (NUL-terminated, bounded by `out_cap`). Returns bytes
        /// written (excluding NUL). Empty if no exception / cleared on success.
        pub fn nexusai_micropython_last_exc_type(out: *mut u8, out_cap: u32) -> u32;

        /// Copy the last raised exception's FULL rendered text (traceback,
        /// source line and message, newlines folded to spaces) into `out`
        /// (NUL-terminated, bounded by `out_cap`). Returns bytes written
        /// (excluding NUL). Empty if no exception / cleared on success.
        pub fn nexusai_micropython_last_exc_text(out: *mut u8, out_cap: u32) -> u32;
    }

    // ── Rust callbacks exported to C ─────────────────────────────────────────

    /// Called by `mp_hal_stdout_tx_strn` in mphalport.c.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_uart_write_bytes(buf: *const u8, len: u32) {
        if buf.is_null() || len == 0 {
            return;
        }
        // SBX-001: stdout writes require AuditWrite capability (the default
        // CLI-script set grants it).  Scripts without that cap cannot leak
        // diagnostics to the operator console.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::AuditWrite,
            "ffi_uart_write",
        ) {
            return;
        }
        let bytes = slice::from_raw_parts(buf, len as usize);
        // DP-002 egress check: UART is a `LogPlain` sink.  Until the content
        // scanner (Wave D) auto-classifies Python output, the declared class
        // is `Public` — Wave D upgrades to `Phi` on regex / DICOM-magic hit.
        let tag = crate::kernel::data_class::TaggedSlice::new(
            bytes,
            crate::kernel::data_class::Classification::Public,
            "python_uart",
        );
        if crate::kernel::data_class::egress_check(
            &tag,
            crate::kernel::data_class::SinkKind::LogPlain,
        )
        .is_err()
        {
            #[cfg(not(test))]
            crate::kernel::refusal_svc::refused(
                0,
                crate::kernel::audit::AuditAction::DlpBlock,
                "ffi_uart_write",
                crate::kernel::crypto::crc32(bytes),
            );
            return;
        }
        let mut uart = drivers::uart::Uart::new();
        for &b in bytes {
            uart.write_byte(b);
        }
    }

    /// Return the current CPU core id for C-side diagnostics.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_current_core_id() -> u32 {
        crate::arch::aarch64::get_core_id() as u32
    }

    /// Called by `mp_hal_stdin_rx_chr` in mphalport.c (blocking REPL input).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_uart_read_byte() -> u8 {
        // Bracket the wait for the CPU-time budget: everything between
        // begin/end is human-typing time and must not count against the
        // script (svc_policy::GENERATED_SCRIPT_CPU_BUDGET_MS, 2026-10-19).
        // No-op when no script is active (plain REPL reads).
        crate::kernel::svc::note_input_wait_begin();
        let mut uart = drivers::uart::Uart::new();
        // 2026-10-27: attached-keyboard input for the REPL / input().  This
        // hook used to read only the UART, so a USB-HID (or virtio) keyboard
        // could not drive Python at all.  Key events go through the console's
        // terminal mapping (scancode_to_bytes: Enter=\r, Backspace=0x7f,
        // arrows/Home/End as VT100 sequences), so the REPL line editor treats
        // them exactly like serial input; multi-byte sequences are buffered
        // and returned one byte per call.
        loop {
            if KB_POS < KB_LEN {
                let b = KB_BUF[KB_POS];
                KB_POS += 1;
                // CR+LF collapse shared with the console line editor
                // (svc::console_crlf_tail, 2026-11-16: the command's LF
                // tail became the script's first, empty, input line).
                if crate::kernel::svc::console_crlf_tail(b) {
                    continue;
                }
                if b == b'\r' || b == b'\n' {
                    crate::kernel::svc::note_input_line();
                }
                crate::kernel::svc::note_input_wait_end();
                return b;
            }
            if let Some(b) = crate::kernel::svc::uart_pushback_pop() {
                if crate::kernel::svc::console_crlf_tail(b) {
                    continue;
                }
                // Line-terminator accounting for the generated-script input
                // cap (svc::note_input_line; 2026-10-19 endless-echo).  A
                // CR+LF terminal counts both bytes — the cap is a runaway
                // guard, not an exact line count, so halving it is fine.
                if b == b'\r' || b == b'\n' {
                    crate::kernel::svc::note_input_line();
                }
                crate::kernel::svc::note_input_wait_end();
                return b;
            }
            if let Some(b) = uart.read_byte_nonblocking() {
                if crate::kernel::svc::console_crlf_tail(b) {
                    continue;
                }
                if b == b'\r' || b == b'\n' {
                    crate::kernel::svc::note_input_line();
                }
                crate::kernel::svc::note_input_wait_end();
                return b;
            }
            // Attached keyboard: pump the devices (the VM hook runs with the
            // console task parked, so nothing else refills the shared ring)
            // and translate key presses to terminal bytes.
            drivers::virtio_input::poll_all();
            while let Some(ev) = drivers::virtio_input::pop_key_event() {
                if !ev.pressed {
                    continue;
                }
                if let Some((buf, len)) = drivers::virtio_input::scancode_to_bytes(ev.code) {
                    KB_BUF = buf;
                    KB_LEN = len;
                    KB_POS = 1;
                    let b = buf[0];
                    if crate::kernel::svc::console_crlf_tail(b) {
                        continue;
                    }
                    if b == b'\r' || b == b'\n' {
                        crate::kernel::svc::note_input_line();
                    }
                    crate::kernel::svc::note_input_wait_end();
                    return b;
                }
            }
            // 2026-09-29 (SVC): input() used to spin here forever with every
            // listener stalled.  Keep the pump running and let the script
            // budget end the wait — returning Ctrl-C makes nexusai_mp_readline
            // return 3 and input() raise KeyboardInterrupt.  2026-10-19: the
            // input-line cap (note_input_line above) arms the same path for
            // generated interactive scripts, which carry no wall-clock
            // budget by design.
            if crate::kernel::svc::take_input_interrupt() {
                crate::kernel::svc::note_input_wait_end();
                return 0x03;
            }
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::PythonVmHook);
            for _ in 0..1000 {
                core::hint::spin_loop();
            }
        }
    }

    /// MicroPython VM hook (MICROPY_VM_HOOK_LOOP/RETURN → nexusai_vm_hook_c →
    /// here).  Returns svc_policy::HookAction as i32.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_vm_hook(stack_used_bytes: u64) -> i32 {
        #[cfg(feature = "fault-injection")]
        super::reset_probe_tick();
        #[cfg(all(feature = "fault-injection", feature = "medical-remote"))]
        {
            crate::kernel::med_app_svc::probe::tick();
            crate::kernel::med_agent_svc::script::tick();
        }
        crate::kernel::svc::vm_hook(stack_used_bytes as usize) as i32
    }

    /// Returns `false` if `path` is unsafe.  A path is rejected when it:
    ///   * contains any control byte (< 0x20) — including embedded NUL,
    ///   * contains a backslash `\` (Windows-style separators are never
    ///     legal under the POSIX-style sandbox),
    ///   * contains ANY segment equal to `..` (rejects `/foo/./../etc` and
    ///     similar pre-canonicalisation traversal attempts; the previous
    ///     implementation only rejected the first segment seen),
    ///   * contains a segment equal to `.` (single-dot is not strictly
    ///     unsafe but tightens canonicalisation, ensuring callers cannot
    ///     hide payloads in the traversal-resistant whitelist),
    ///   * is absolute (starts with `/`) but lies outside the per-app
    ///     sandbox allowlist (delegated to `sandbox_path_allowed`).
    ///
    /// Callers that proceed on `false` must NOT log a regular FS-error
    /// audit; they must emit `AuditAction::CapabilityDeny` so the audit
    /// chain shows a denied attempt (not a benign ENOENT).
    #[inline]
    fn path_is_safe(path: &str) -> bool {
        // Control bytes (NUL, CR, LF, …) and backslashes are always rejected,
        // wherever they appear — they enable terminal injection, header
        // smuggling, or Windows-style traversal.
        for &b in path.as_bytes() {
            if b < 0x20 || b == b'\\' {
                return false;
            }
        }
        // Walk every '/'-separated segment.  Reject `..` anywhere in the
        // path (not just the first match — the previous implementation
        // returned `false` from inside the loop, which the borrow-checker
        // forced to short-circuit in some refactors), and reject `.`
        // segments to keep canonicalisation tight.
        for segment in path.split('/') {
            if segment == ".." || segment == "." {
                return false;
            }
        }
        sandbox_path_allowed(path)
    }

    /// The row of a file call that was allowed: one per call, never counted
    /// together.  The caller is done with the file system, so the queue may be
    /// written out here: a script that reads files in a loop is not to outrun it.
    /// That changes the size of files in /var/log, so measure after this.
    fn file_row(
        user: u32,
        action: crate::kernel::audit::AuditAction,
        what: &'static str,
        result: crate::kernel::audit::AuditResult,
        hash: u32,
    ) {
        crate::kernel::audit::audit_log(user, action, what, result, hash);
        crate::kernel::audit::flush_if_pressured();
    }

    /// Read file stats for MicroPython os.stat
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_stat(
        path: *const u8,
        path_len: u32,
        is_dir_out: *mut bool,
        size_out: *mut u32,
    ) -> i32 {
        if path.is_null() || is_dir_out.is_null() || size_out.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsRead,
            "ffi_fs_stat",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) {
            // SBX-001 / IMPORTANT #7: traversal/control-byte rejection is a
            // capability-class denial, not a benign FS error.  Emit
            // CapabilityDeny so the audit chain attributes the attempt.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_stat",
                path_hash,
            );
            return -1;
        }

        // Received DICOM objects (/rec/dicom) are patient data: the same gate
        // as the other kept records.  Security review 2026-12-12.
        if !crate::kernel::med_chan_svc::script_store_access(path_str, None) {
            return -1;
        }
        // Operator FS ACL (2026-12-25), as in `nexusai_fs_listdir`.
        if !crate::kernel::fs_acl::read_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_stat",
                path_hash,
            );
            return -1;
        }

        let result = if crate::kernel::fs::stat_path(path_str).is_ok() {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Failure
        };
        file_row(
            u32::MAX,
            crate::kernel::audit::AuditAction::DataRead,
            "fs_stat",
            result,
            path_hash,
        );
        // The size only now: that row may have made a file of /var/log longer,
        // and the caller reserves what it is told (2026-12-24).
        let Ok((node_type, file_size)) = crate::kernel::fs::stat_path(path_str) else {
            return -1;
        };
        *is_dir_out = matches!(node_type, crate::kernel::fs::NodeType::Directory);
        // C ABI is u32; EFS2 sizes are u64 — saturate.
        *size_out = u32::try_from(file_size).unwrap_or(u32::MAX);
        0
    }

    /// Create directory for MicroPython os.mkdir
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_mkdir(path: *const u8, path_len: u32) -> i32 {
        if path.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_mkdir",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_mkdir",
                path_hash,
            );
            return -1;
        }
        // Operator FS ACL (2026-10-26): see nexusai_fs_write_file.
        if !crate::kernel::fs_acl::write_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_mkdir",
                path_hash,
            );
            return -1;
        }

        match crate::kernel::fs::create_dir_path(path_str) {
            Ok(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_mkdir",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_mkdir",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                -1
            }
        }
    }

    /// Remove path for MicroPython os.remove / os.rmdir
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_remove(path: *const u8, path_len: u32) -> i32 {
        if path.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_remove",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_remove",
                path_hash,
            );
            return -1;
        }
        // Operator FS ACL (2026-10-26): see nexusai_fs_write_file.
        if !crate::kernel::fs_acl::write_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_remove",
                path_hash,
            );
            return -1;
        }

        match crate::kernel::fs::delete_path(path_str) {
            Ok(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataDelete,
                    "fs_remove",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataDelete,
                    "fs_remove",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                -1
            }
        }
    }

    /// `nexusai_fs_write_file` results (see `os_write_errno` in nexusai_mp.c).
    pub const FS_WRITE_DENIED: i32 = -1; // capability, traversal or FS ACL
    pub const FS_WRITE_NO_FOLDER: i32 = -2; // a parent folder is missing
    pub const FS_WRITE_IS_FOLDER: i32 = -3; // the path names a folder
    pub const FS_WRITE_FULL: i32 = -4; // no space, inode or entry left
    pub const FS_WRITE_NO_STORAGE: i32 = -5; // no volume mounted
    pub const FS_WRITE_IO: i32 = -6; // the write itself failed
    pub const FS_WRITE_BAD_NAME: i32 = -7; // name too long or not a valid path
    /// Storage is OFF and the path is a clinical place (degraded final
    /// review m-3, 2026-11-27): EACCES with the console's refusal text.
    pub const FS_WRITE_STORAGE_OFF: i32 = -8;

    /// The persistence refusal text for `nexusai_mp.c` (m-3): the Python
    /// `OSError` message is the very string the console prints.  Static.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_persistence_refusal_text(len: *mut u32) -> *const u8 {
        let t = crate::kernel::persistence_policy::refusal_text();
        if !len.is_null() {
            *len = u32::try_from(t.len()).unwrap_or(0);
        }
        t.as_ptr()
    }

    fn fs_write_code(e: crate::kernel::fs::FsError) -> i32 {
        use crate::kernel::fs::FsError;
        match e {
            FsError::NotFound | FsError::NotDirectory => FS_WRITE_NO_FOLDER,
            FsError::NotFile => FS_WRITE_IS_FOLDER,
            FsError::NoBlockSpace
            | FsError::NoInodeSpace
            | FsError::NoDirentSpace
            | FsError::FileTooLarge => FS_WRITE_FULL,
            FsError::NotInitialized | FsError::UnsupportedBackend => FS_WRITE_NO_STORAGE,
            FsError::NameTooLong | FsError::InvalidPath => FS_WRITE_BAD_NAME,
            _ => FS_WRITE_IO,
        }
    }

    /// Write `data_len` bytes to `path`, replacing the file if it exists.
    /// Returns 0 on success, or one of the `FS_WRITE_*` codes above, which
    /// `nexusai_mp.c` maps to an errno (2026-11-22, board Text Log app
    /// "Save error: 5": every failure used to be -1 -> EIO, so a refused
    /// path, a missing folder and a card error read the same).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_write_file(
        path: *const u8,
        path_len: u32,
        data: *const u8,
        data_len: u32,
    ) -> i32 {
        if path.is_null() || data.is_null() {
            return FS_WRITE_DENIED;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_write_file",
        ) {
            return FS_WRITE_DENIED;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_write_file",
                path_hash,
            );
            return FS_WRITE_DENIED;
        }
        // Operator FS ACL (2026-10-26): script writes are operator-reachable
        // mutations and honour the same table as the console verbs — rw
        // roots only by default (/var, /rec, /sandbox, /opt/nxskills,
        // /videos); the denial is audited like a traversal attempt.
        if !crate::kernel::fs_acl::write_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_write_file",
                path_hash,
            );
            // m-3 (2026-11-27): a storage-OFF refusal says so, not "not
            // allowed here".
            if crate::kernel::fs_acl::persistence_refusal(path_str).is_some() {
                return FS_WRITE_STORAGE_OFF;
            }
            return FS_WRITE_DENIED;
        }
        let bytes = slice::from_raw_parts(data, data_len as usize);
        // 2026-11-22: replace in ONE metadata commit.  This used to delete
        // the old file (ignoring a failed delete) and then create a new one,
        // so a failed create lost the old contents — the Text Log app
        // rewrites its whole log per save, one failure lost every entry —
        // and a delete that failed left the create to fail with
        // already-exists.  `upsert_file_path` writes the new data to fresh
        // space and only the commit switches the file over
        // (`op_write_file_fresh`), so on any error the old file stays.
        match crate::kernel::fs::upsert_file_path(path_str, bytes) {
            Ok(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_write_file",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(e) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_write_file",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                fs_write_code(e)
            }
        }
    }

    /// Writable `open()` pre-flight (2026-11-21, QEMU storage run).  The
    /// whole-file `open(p, 'w')` buffers in RAM and writes at close(), so a
    /// missing parent folder or an ACL-denied path used to surface only as
    /// OSError(EIO) from close() — after the script had "written" its data,
    /// and with nothing saved (a fresh card has no `/rec` until `rec create`).
    /// Same gates as `nexusai_fs_write_file` (FsWrite, traversal, operator
    /// ACL), and it needs FsWrite only: a write-only grant must not need
    /// FsRead just to stat the parent.  Returns 0 ok, -1 denied, -2 parent
    /// folder missing.  Relative paths pass; the write path decides them.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_write_precheck(path: *const u8, path_len: u32) -> i32 {
        if path.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_write_precheck",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        if !path_is_safe(path_str) || !crate::kernel::fs_acl::write_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_write_precheck",
                crate::kernel::audit_path::path_hash(path_str),
            );
            // m-3 (2026-11-27): `open()` raises the storage-OFF text too.
            if path_is_safe(path_str)
                && crate::kernel::fs_acl::persistence_refusal(path_str).is_some()
            {
                return FS_WRITE_STORAGE_OFF;
            }
            return -1;
        }
        match crate::kernel::fs_write_policy::parent_dir(path_str) {
            Some(parent) => match crate::kernel::fs::stat_path(parent) {
                Ok((crate::kernel::fs::NodeType::Directory, _)) => 0,
                _ => -2,
            },
            None => 0,
        }
    }

    /// Append `data` to `path` (creating it when absent) behind exactly the
    /// gates of `nexusai_fs_write_file`: sandbox `FsWrite`, traversal check,
    /// operator FS ACL, `DataWrite` audit row.  For the NXUI `append:`
    /// builtin (2026-11-03): read-everything-then-replace lost the whole log
    /// when the re-create failed (the replace deletes first) and could not
    /// append past its read buffer; `fs::append_file_path` adds an extent
    /// and leaves the existing bytes alone.
    pub(crate) fn fs_append_gated(path_str: &str, bytes: &[u8]) -> bool {
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_append_file",
        ) {
            return false;
        }
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) || !crate::kernel::fs_acl::write_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_append_file",
                path_hash,
            );
            return false;
        }
        let result = match crate::kernel::fs::resolve_path(path_str) {
            Ok(None) => crate::kernel::fs::create_file_path(path_str, bytes).map(|_| ()),
            Ok(Some(_)) => crate::kernel::fs::append_file_path(path_str, bytes),
            Err(e) => Err(e),
        };
        let outcome = if result.is_ok() {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Failure
        };
        file_row(
            u32::MAX,
            crate::kernel::audit::AuditAction::DataWrite,
            "fs_append_file",
            outcome,
            path_hash,
        );
        result.is_ok()
    }

    /// Read file contents for MicroPython imports backed by the OS filesystem.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_read_file(
        path: *const u8,
        path_len: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
        out_len: *mut u32,
    ) -> i32 {
        if path.is_null() || out_buf.is_null() || out_len.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsRead,
            "ffi_fs_read_file",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_read_file",
                path_hash,
            );
            return -1;
        }
        // Operator FS ACL (2026-10-26): reads are free unless an entry says
        // `deny` — same rule as the console read verbs.
        if !crate::kernel::fs_acl::read_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_read_file",
                path_hash,
            );
            return -1;
        }

        // Received DICOM objects (/rec/dicom) are patient data: the same gate
        // as the other kept records.  Security review 2026-12-12.
        if !crate::kernel::med_chan_svc::script_store_access(path_str, Some(1)) {
            return -1;
        }

        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        match crate::kernel::fs::read_file_path(path_str, out) {
            Ok(len) => {
                *out_len = len as u32;
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataRead,
                    "fs_read_file",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(crate::kernel::fs::FsError::BufferTooSmall) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataRead,
                    "fs_read_file",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                -2
            }
            Err(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataRead,
                    "fs_read_file",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                -1
            }
        }
    }

    /// The folder the running app imports from, or 0 when the common import
    /// rules hold (2026-12-24, `app_identity::import_root`).
    ///
    /// # Safety
    /// `out` points to `out_len` writable bytes.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_app_import_root(out: *mut u8, out_len: u32) -> u32 {
        let Some(root) = crate::kernel::app_identity::import_root() else {
            return 0;
        };
        // An app name is at most 24 bytes, the C buffer holds 63.
        let n = root.len().min(out_len as usize);
        slice::from_raw_parts_mut(out, n).copy_from_slice(&root.as_bytes()[..n]);
        n as u32
    }

    /// May these bytes, just read from `path`, be run as code?
    ///
    /// # Safety
    /// Both pointers are readable for their lengths.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_app_import_allowed(
        path: *const u8,
        path_len: u32,
        data: *const u8,
        data_len: u32,
    ) -> i32 {
        let path = core::str::from_utf8(slice::from_raw_parts(path, path_len as usize));
        let data = slice::from_raw_parts(data, data_len as usize);
        i32::from(path.is_ok_and(|p| crate::kernel::app_identity::import_allowed(p, data)))
    }

    fn write_agent_ask_response(out_buf: *mut u8, out_buf_len: u32, text: &str) -> i32 {
        if out_buf.is_null() || out_buf_len == 0 {
            return -1;
        }
        let out = unsafe { slice::from_raw_parts_mut(out_buf, out_buf_len as usize) };
        let bytes = text.as_bytes();
        let n = bytes.len().min(out.len().saturating_sub(1));
        out[..n].copy_from_slice(&bytes[..n]);
        out[n] = 0;
        n as i32
    }

    fn cmd_eq(cmd: &[u8], token: &[u8]) -> bool {
        cmd.eq_ignore_ascii_case(token)
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_agent_run_command(cmd: *const u8, cmd_len: u32) -> i32 {
        if cmd.is_null() || cmd_len == 0 {
            return -1;
        }
        // Agent commands include time-sync (which hits NTP), wifi status,
        // and other privileged operations.  Require RbacChange — the most
        // restrictive cap — so default-CLI scripts cannot invoke this path.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::RbacChange,
            "ffi_agent_run",
        ) {
            return -1;
        }
        let cmd_bytes = slice::from_raw_parts(cmd, cmd_len as usize);
        let cmd_text = match core::str::from_utf8(cmd_bytes) {
            Ok(s) => s.trim(),
            Err(_) => return -1,
        };
        if cmd_text.is_empty() {
            return -1;
        }

        let mut uart = drivers::uart::Uart::new();
        let bytes = cmd_text.as_bytes();

        if cmd_eq(bytes, b"time sync") {
            if crate::kernel::ntp::sync_time() {
                uart.write_line("agent-python: time sync ok");
                return 0;
            }
            uart.write_line("agent-python: time sync failed");
            return -2;
        }

        if cmd_eq(bytes, b"time status") || cmd_eq(bytes, b"time now") {
            let secs = crate::kernel::ntp::current_time_secs();
            if secs > 0 {
                let line = format!(
                    "agent-python: time {}",
                    crate::kernel::ntp::current_time_string()
                );
                uart.write_line(&line);
            } else {
                uart.write_line("agent-python: time not synchronized (run 'time sync')");
            }
            return 0;
        }

        if cmd_eq(bytes, b"wifi status") {
            crate::drivers::wifi_rk3588::print_status(&mut uart);
            return 0;
        }

        if cmd_eq(bytes, b"net status") || cmd_eq(bytes, b"status") {
            let ip = crate::kernel::net::our_ip();
            let line = format!(
                "agent-python: net ip={}.{}.{}.{}",
                ip[0], ip[1], ip[2], ip[3]
            );
            uart.write_line(&line);
            return 0;
        }

        if cmd_eq(bytes, b"agent status") {
            let st = crate::kernel::agent_control::status();
            let mode = match st.autonomy_mode {
                crate::kernel::agent_control::AutonomyMode::Off => "off",
                crate::kernel::agent_control::AutonomyMode::Advisory => "advisory",
                crate::kernel::agent_control::AutonomyMode::Staged => "staged",
                crate::kernel::agent_control::AutonomyMode::Full => "full",
            };
            let line = format!(
                "agent-python: enabled={} autonomy={}",
                if st.enabled { 1 } else { 0 },
                mode
            );
            uart.write_line(&line);
            return 0;
        }

        if cmd_eq(bytes, b"llm status") {
            let st = crate::kernel::llm_runtime::status();
            let mode = match st.mode {
                crate::kernel::llm_runtime::RuntimeMode::Off => "off",
                crate::kernel::llm_runtime::RuntimeMode::Shadow => "shadow",
                crate::kernel::llm_runtime::RuntimeMode::Interactive => "interactive",
            };
            let line = format!(
                "agent-python: llm mode={} loaded={}",
                mode,
                if st.selected_model_slot.is_some() {
                    1
                } else {
                    0
                }
            );
            uart.write_line(&line);
            return 0;
        }

        uart.write_line("agent-python: denied command (allowed: status, net status, wifi status, time status, time sync, agent status, llm status)");
        -3
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_agent_ask(
        prompt: *const u8,
        prompt_len: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if prompt.is_null() || prompt_len == 0 {
            return write_agent_ask_response(out_buf, out_buf_len, "agent: empty prompt");
        }
        // The agent answers can include external LLM calls — gate on
        // NetworkOut so scripts without outbound capability cannot use
        // the agent path as a covert exfil channel.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "ffi_agent_ask",
        ) {
            return write_agent_ask_response(out_buf, out_buf_len, "agent: capability denied");
        }
        // Second gate (2026-09-11): scripts may only reach the agent while
        // agent autonomy is Staged or Full.
        if !ffi_llm_autonomy_allows() {
            return write_agent_ask_response(out_buf, out_buf_len, "agent: autonomy below staged");
        }
        let prompt_bytes = slice::from_raw_parts(prompt, prompt_len as usize);
        let prompt_text = match core::str::from_utf8(prompt_bytes) {
            Ok(s) => s,
            Err(_) => {
                return write_agent_ask_response(
                    out_buf,
                    out_buf_len,
                    "agent: prompt must be valid utf-8",
                )
            }
        };
        let lower = prompt_text.as_bytes();

        if lower.windows(2).any(|w| w.eq_ignore_ascii_case(b"ip")) {
            let ip = crate::kernel::net::our_ip();
            let msg = format!("agent: net ip={}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]);
            return write_agent_ask_response(out_buf, out_buf_len, &msg);
        }

        if lower.windows(4).any(|w| w.eq_ignore_ascii_case(b"time")) {
            let secs = crate::kernel::ntp::current_time_secs();
            if secs > 0 {
                let msg = format!("agent: {}", crate::kernel::ntp::current_time_string());
                return write_agent_ask_response(out_buf, out_buf_len, &msg);
            }
            return write_agent_ask_response(
                out_buf,
                out_buf_len,
                "agent: time is not synchronized; run time sync",
            );
        }

        write_agent_ask_response(
            out_buf,
            out_buf_len,
            "agent: ready. Ask for status, net ip, wifi status, time status, or run allowlisted commands via _agent.run().",
        )
    }

    /// Returns 1 if the current call context holds Permission::ManageAgents,
    /// else 0.
    ///
    /// TODO(sessions): once CliState carries a per-session user_id, replace
    /// the body with:
    ///
    ///     crate::kernel::rbac::with_user_registry(|r| {
    ///         if r.has_permission(current_user, crate::kernel::rbac::Permission::ManageAgents) {
    ///             1
    ///         } else {
    ///             0
    ///         }
    ///     })
    ///
    /// Today: returns 1 unconditionally. The shell is currently always-trusted
    /// (no session subsystem), so this matches the rest of the boot path. The
    /// `_require_manage` gate in agent_os.py is in place structurally so
    /// landing sessions only requires changing this function body.
    ///
    /// Deliberately does NOT call `UserRegistry::kernel_has_permission` —
    /// that method's contract forbids reachability from FFI paths.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_check_manage_agents() -> i32 {
        1
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_rename(
        old_path: *const u8,
        old_path_len: u32,
        new_path: *const u8,
        new_path_len: u32,
    ) -> i32 {
        if old_path.is_null() || new_path.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_rename",
        ) {
            return -1;
        }
        let old_p = slice::from_raw_parts(old_path, old_path_len as usize);
        let new_p = slice::from_raw_parts(new_path, new_path_len as usize);
        let old_str = match core::str::from_utf8(old_p) {
            Ok(s) => s,
            _ => return -1,
        };
        let new_str = match core::str::from_utf8(new_p) {
            Ok(s) => s,
            _ => return -1,
        };
        // data_hash mixes both paths so the audit entry is distinct from a
        // single-path operation on either endpoint.
        let path_hash = crate::kernel::audit_path::path_hash(old_str)
            ^ crate::kernel::audit_path::path_hash(new_str);
        if !path_is_safe(old_str) || !path_is_safe(new_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_rename",
                path_hash,
            );
            return -1;
        }
        // Received DICOM objects (/rec/dicom) are patient data: the same gate
        // as the other kept records.  Security review 2026-12-12.
        if !crate::kernel::med_chan_svc::script_store_access(old_str, Some(1)) {
            return -1;
        }
        // The gate above is decided on the path, so the store directory
        // and the directories above it never move from a script: the
        // objects would land where no gate looks.  Nor may anything be
        // renamed ONTO them.  Security review 2026-12-12.
        if crate::kernel::med_chan::is_dicom_store_root_or_above(old_str)
            || crate::kernel::med_chan::is_dicom_store_root_or_above(new_str)
        {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_rename",
                path_hash,
            );
            return -1;
        }
        // Operator FS ACL (2026-10-26): rename mutates BOTH endpoints — see
        // nexusai_fs_write_file.
        if !crate::kernel::fs_acl::rename_allowed(old_str, new_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_rename",
                path_hash,
            );
            return -1;
        }
        match crate::kernel::fs::rename_path(old_str, new_str) {
            Ok(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_rename",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_rename",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                -1
            }
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_copy(
        old_path: *const u8,
        old_path_len: u32,
        new_path: *const u8,
        new_path_len: u32,
    ) -> i32 {
        if old_path.is_null() || new_path.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_fs_copy",
        ) {
            return -1;
        }
        let old_p = slice::from_raw_parts(old_path, old_path_len as usize);
        let new_p = slice::from_raw_parts(new_path, new_path_len as usize);
        let old_str = match core::str::from_utf8(old_p) {
            Ok(s) => s,
            _ => return -1,
        };
        let new_str = match core::str::from_utf8(new_p) {
            Ok(s) => s,
            _ => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(old_str)
            ^ crate::kernel::audit_path::path_hash(new_str);
        if !path_is_safe(old_str) || !path_is_safe(new_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_copy",
                path_hash,
            );
            return -1;
        }
        // Received DICOM objects (/rec/dicom) are patient data: the same gate
        // as the other kept records.  Security review 2026-12-12.
        if !crate::kernel::med_chan_svc::script_store_access(old_str, Some(1)) {
            return -1;
        }
        // Operator FS ACL (2026-10-26): copy reads the source and writes the
        // destination — see nexusai_fs_write_file.
        if !crate::kernel::fs_acl::read_allowed(old_str)
            || !crate::kernel::fs_acl::write_allowed(new_str)
        {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_copy",
                path_hash,
            );
            return -1;
        }

        let mut buf = alloc::vec::Vec::new();
        match crate::kernel::fs::stat_path(old_str) {
            Ok((_, size)) => {
                let _ = buf.try_reserve(size as usize).map_err(|_| ());
                buf.resize(size as usize, 0);
            }
            Err(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataWrite,
                    "fs_copy",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                return -1;
            }
        };
        let rc = match crate::kernel::fs::read_file_path(old_str, &mut buf) {
            Ok(_) => match crate::kernel::fs::upsert_file_path(new_str, &buf) {
                Ok(_) => 0,
                Err(_) => -1,
            },
            Err(_) => -1,
        };
        let result = if rc == 0 {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Failure
        };
        file_row(
            u32::MAX,
            crate::kernel::audit::AuditAction::DataWrite,
            "fs_copy",
            result,
            path_hash,
        );
        rc
    }

    /// Read directory entries for MicroPython os.listdir
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fs_listdir(
        path: *const u8,
        path_len: u32,
        ctx: *mut core::ffi::c_void,
        cb: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *const u8, u32)>,
    ) -> i32 {
        if path.is_null() || cb.is_none() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsRead,
            "ffi_fs_listdir",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let cb = cb.unwrap();

        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        if !path_is_safe(path_str) {
            // SBX-001 / IMPORTANT #7: capability-class denial on traversal.
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_listdir",
                path_hash,
            );
            return -1;
        }

        // Received DICOM objects (/rec/dicom) are patient data: the same gate
        // as the other kept records.  Security review 2026-12-12.
        if !crate::kernel::med_chan_svc::script_store_access(path_str, None) {
            return -1;
        }
        // Operator FS ACL (2026-12-25): a closed folder keeps its names too.
        if !crate::kernel::fs_acl::read_allowed(path_str) {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "fs_listdir",
                path_hash,
            );
            return -1;
        }

        let inode = match crate::kernel::fs::resolve_path(path_str) {
            Ok(Some(idx)) => idx,
            _ => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataRead,
                    "fs_listdir",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                return -1;
            }
        };

        const MAX_RESULTS: usize = 64;
        let mut entries = [crate::kernel::fs::DirListEntry {
            inode_id: 0,
            node_type: crate::kernel::fs::NodeType::File,
            name_len: 0,
            name: [0; 32],
            mode: 0,
            size: 0,
            mtime_unix: 0,
        }; MAX_RESULTS];

        match crate::kernel::fs::list_dir(inode, &mut entries) {
            Ok(count) => {
                for i in 0..count.min(MAX_RESULTS) {
                    let entry = &entries[i];
                    if entry.inode_id == 0xffff {
                        continue;
                    } // skip empty marker if any
                    cb(ctx, entry.name.as_ptr(), entry.name_len as u32);
                }
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataRead,
                    "fs_listdir",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(_) => {
                file_row(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::DataRead,
                    "fs_listdir",
                    crate::kernel::audit::AuditResult::Failure,
                    path_hash,
                );
                -1
            }
        }
    }

    /// Called by the malloc shim in nexusai_mp.c.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_alloc(size: u32, align: u32) -> *mut u8 {
        if size == 0 {
            return core::ptr::NonNull::<u8>::dangling().as_ptr();
        }
        if !sandbox_try_reserve_memory(size as usize) {
            return core::ptr::null_mut();
        }
        match alloc::alloc::Layout::from_size_align(size as usize, align as usize) {
            Ok(layout) => alloc::alloc::alloc(layout),
            Err(_) => {
                sandbox_release_memory(size as usize);
                core::ptr::null_mut()
            }
        }
    }

    /// Called by the free shim in nexusai_mp.c.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_free(ptr: *mut u8, size: u32, align: u32) {
        if ptr.is_null() || size == 0 {
            return;
        }
        if let Ok(layout) = alloc::alloc::Layout::from_size_align(size as usize, align as usize) {
            alloc::alloc::dealloc(ptr, layout);
        }
        sandbox_release_memory(size as usize);
    }

    /// Allocate a page-aligned, zeroed region for the MicroPython GC heap.
    ///
    /// The historical frame-allocator path can hand back addresses that are
    /// awkward for early MicroPython init under the current QEMU/HVF feature
    /// mix.  For the single long-lived GC heap, a normal mapped kernel
    /// allocation is sufficient and avoids that init-time stall.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_alloc_frames(bytes: usize) -> *mut u8 {
        use crate::kernel::memory::PAGE_SIZE_4K;
        if bytes == 0 {
            return core::ptr::null_mut();
        }
        if !sandbox_try_reserve_memory(bytes) {
            return core::ptr::null_mut();
        }
        match alloc::alloc::Layout::from_size_align(bytes, PAGE_SIZE_4K) {
            Ok(layout) => {
                let ptr = alloc::alloc::alloc_zeroed(layout);
                if ptr.is_null() {
                    sandbox_release_memory(bytes);
                }
                ptr
            }
            Err(_) => {
                sandbox_release_memory(bytes);
                core::ptr::null_mut()
            }
        }
    }

    /// Called by the `onnx` native module: run inference on a model.
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_run_model(
        path: *const u8,
        path_len: u32,
        input: *const u8,
        input_len: u32,
        out_backend: *mut u8, // 0=cpu 1=npu 2=hybrid
        out_output_len: *mut u32,
    ) -> i32 {
        if path.is_null() || input.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::onnx::MODEL_PATH_MAX
            || (input_len as usize) > crate::kernel::onnx::ONNX_FFI_INPUT_MAX
        {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "onnx_run_model",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let input_bytes = slice::from_raw_parts(input, input_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        match crate::kernel::onnx::run_model_path(path_str, input_bytes) {
            Ok(outcome) => {
                if !out_backend.is_null() {
                    *out_backend = match outcome.backend {
                        crate::kernel::onnx::ExecutionBackend::CpuOnly => 0,
                        crate::kernel::onnx::ExecutionBackend::NpuOnly => 1,
                        crate::kernel::onnx::ExecutionBackend::Hybrid => 2,
                    };
                }
                if !out_output_len.is_null() {
                    *out_output_len = outcome.output_len as u32;
                }
                0
            }
            Err(_) => -1,
        }
    }

    /// Called by the `onnx` native module: inspect a model without running it.
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_inspect_model(
        path: *const u8,
        path_len: u32,
        out_total_ops: *mut u32,
        out_npu_ops: *mut u32,
    ) -> i32 {
        if path.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::onnx::MODEL_PATH_MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "onnx_inspect_model",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        match crate::kernel::onnx::inspect_model_path(path_str) {
            Ok(summary) => {
                if !out_total_ops.is_null() {
                    *out_total_ops = summary.total_ops;
                }
                if !out_npu_ops.is_null() {
                    *out_npu_ops = summary.npu_supported_ops;
                }
                0
            }
            Err(_) => -1,
        }
    }

    /// Load a model into the cache; returns handle (0-3) or -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_load_model(path: *const u8, path_len: u32) -> i32 {
        if path.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::onnx::MODEL_PATH_MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "onnx_load_model",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        match crate::kernel::onnx::load_model(path_str) {
            Ok(handle) => handle as i32,
            Err(_) => -1,
        }
    }

    /// Release a model slot by handle.  Returns 0 if freed, -1 if invalid.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_close_model(handle: u32) -> i32 {
        if crate::kernel::onnx::close_model(handle as usize) {
            0
        } else {
            -1
        }
    }

    /// Release all cached models.  Returns the number of slots freed.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_clear_all() -> u32 {
        crate::kernel::onnx::clear_all() as u32
    }

    /// Run inference on a cached model by handle (no disk read).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_run_handle(
        handle: u32,
        input: *const u8,
        input_len: u32,
        out_backend: *mut u8,
        out_output_len: *mut u32,
    ) -> i32 {
        if input.is_null() {
            return -1;
        }
        if (input_len as usize) > crate::kernel::onnx::ONNX_FFI_INPUT_MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "onnx_run_handle",
                0,
            );
            return -1;
        }
        let input_bytes = slice::from_raw_parts(input, input_len as usize);
        match crate::kernel::onnx::run_model_handle(handle as usize, input_bytes) {
            Ok(outcome) => {
                if !out_backend.is_null() {
                    *out_backend = match outcome.backend {
                        crate::kernel::onnx::ExecutionBackend::CpuOnly => 0,
                        crate::kernel::onnx::ExecutionBackend::NpuOnly => 1,
                        crate::kernel::onnx::ExecutionBackend::Hybrid => 2,
                    };
                }
                if !out_output_len.is_null() {
                    *out_output_len = outcome.output_len as u32;
                }
                0
            }
            Err(_) => -1,
        }
    }

    /// Like nexusai_onnx_run_model but also returns npu_job_id, npu_ops,
    /// cpu_ops from the full InferenceOutcome.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_run_model_verbose(
        path: *const u8,
        path_len: u32,
        input: *const u8,
        input_len: u32,
        out_backend: *mut u8,
        out_output_len: *mut u32,
        out_npu_job_id: *mut u32,
        out_npu_ops: *mut u32,
        out_cpu_ops: *mut u32,
    ) -> i32 {
        if path.is_null() || input.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::onnx::MODEL_PATH_MAX
            || (input_len as usize) > crate::kernel::onnx::ONNX_FFI_INPUT_MAX
        {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "onnx_run_model_verbose",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let input_bytes = slice::from_raw_parts(input, input_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        match crate::kernel::onnx::run_model_path(path_str, input_bytes) {
            Ok(outcome) => {
                if !out_backend.is_null() {
                    *out_backend = match outcome.backend {
                        crate::kernel::onnx::ExecutionBackend::CpuOnly => 0,
                        crate::kernel::onnx::ExecutionBackend::NpuOnly => 1,
                        crate::kernel::onnx::ExecutionBackend::Hybrid => 2,
                    };
                }
                if !out_output_len.is_null() {
                    *out_output_len = outcome.output_len as u32;
                }
                if !out_npu_job_id.is_null() {
                    *out_npu_job_id = outcome.npu_job_id;
                }
                if !out_npu_ops.is_null() {
                    *out_npu_ops = outcome.npu_supported_ops;
                }
                if !out_cpu_ops.is_null() {
                    *out_cpu_ops = outcome.cpu_fallback_ops;
                }
                0
            }
            Err(_) => -1,
        }
    }

    /// Return NPU telemetry counters: queue_depth, queue_drops, inflight_job_id.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_npu_stats(
        out_queue_depth: *mut u32,
        out_queue_drops: *mut u32,
        out_inflight_job: *mut u32,
    ) {
        let t = crate::drivers::npu::telemetry();
        if !out_queue_depth.is_null() {
            *out_queue_depth = t.queue_depth;
        }
        if !out_queue_drops.is_null() {
            *out_queue_drops = t.queue_drops;
        }
        if !out_inflight_job.is_null() {
            *out_inflight_job = t.inflight_job_id;
        }
    }

    // ── NXGraph FFI (`import nxgraph` → nexusai_mp.c → these symbols) ────
    //
    // Unlike the 16 KiB-capped `onnx` runtime above, this exposes the
    // NXGraph v1 flat format (tools/onnx_to_nxgraph.py) so Python scripts
    // can run real-size CNN/ViT/MLP models with NPU matvec dispatch — the
    // same engine as the console's `ai nxgraph run`.  Two-step API: probe
    // parses the model and reports geometry, run executes with a caller
    // supplied f32 input blob (little-endian, exactly input_numel*4 bytes)
    // and copies the output tensor into a caller-supplied buffer.

    /// Shared load+parse: reads the model from the kernel FS (mirrors the
    /// console's load_file_bytes) and validates the NXG1 v1 records.
    /// Parse enforces the record/arena budgets (nxgraph.rs MAX_*), so a
    /// hostile or truncated file is rejected before any arena allocation.
    fn load_nxgraph_model(path_str: &str) -> Option<crate::kernel::nxgraph::NxModel> {
        if !crate::kernel::fs_acl::read_allowed(path_str) {
            return None;
        }
        let (node_type, size) = crate::kernel::fs::stat_path(path_str).ok()?;
        if node_type != crate::kernel::fs::NodeType::File {
            return None;
        }
        let mut bytes = alloc::vec![0u8; size as usize];
        let len = crate::kernel::fs::read_file_path(path_str, &mut bytes).ok()?;
        bytes.truncate(len);
        crate::kernel::nxgraph::NxModel::parse(&bytes).ok()
    }

    /// Parse an NXGraph model and report its geometry without running it.
    /// Out params (all optional): input/output f32 element counts, op and
    /// weight record counts.  Returns 0 on success, -1 on any failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_nxgraph_probe(
        path: *const u8,
        path_len: u32,
        out_input_numel: *mut u32,
        out_output_numel: *mut u32,
        out_ops: *mut u32,
        out_weights: *mut u32,
    ) -> i32 {
        if path.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::onnx::MODEL_PATH_MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "nxgraph_probe",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        let Some(model) = load_nxgraph_model(path_str) else {
            return -1;
        };
        if !out_input_numel.is_null() {
            *out_input_numel = model.input_numel() as u32;
        }
        if !out_output_numel.is_null() {
            *out_output_numel = model.output_numel() as u32;
        }
        if !out_ops.is_null() {
            *out_ops = model.op_count();
        }
        if !out_weights.is_null() {
            *out_weights = model.weight_count();
        }
        0
    }

    /// Run an NXGraph model once through `NxNpuBackend`.
    ///
    /// `input` is the graph input as little-endian f32 bytes (exactly
    /// input_numel*4); `out` receives the output tensor the same way and
    /// must hold at least output_numel*4 bytes (query both with
    /// `nexusai_nxgraph_probe`).  Return codes: 0 ok, -1 generic/parse/
    /// budget failure, -2 input length mismatch, -3 output buffer too
    /// small, -4 execution failure.  Matvec counters mirror the console
    /// `ai nxgraph run` summary so scripts can verify NPU offload.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_nxgraph_run(
        path: *const u8,
        path_len: u32,
        input: *const u8,
        input_len: u32,
        out: *mut u8,
        out_cap: u32,
        out_output_len: *mut u32,
        out_npu_matvecs: *mut u32,
        out_cpu_matvecs: *mut u32,
    ) -> i32 {
        if path.is_null() || input.is_null() || out.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::onnx::MODEL_PATH_MAX
            || (input_len as usize) > crate::kernel::onnx::ONNX_FFI_INPUT_MAX
        {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "nxgraph_run",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        let Some(mut model) = load_nxgraph_model(path_str) else {
            return -1;
        };
        if input_len as usize != model.input_numel() * 4 {
            return -2;
        }
        let need_out = model.output_numel() * 4;
        if (out_cap as usize) < need_out {
            return -3;
        }
        let input_bytes = slice::from_raw_parts(input, input_len as usize);
        let mut input_f32 = alloc::vec![0.0f32; model.input_numel()];
        for (dst, chunk) in input_f32.iter_mut().zip(input_bytes.chunks_exact(4)) {
            *dst = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        // 2026-11-15 (final review I2, carried to the Python path): keep the
        // run in ONE numeric family — an M=1 matvec the NPU backend declines
        // (no blob for the geometry, DMA pressure) is served on the int8
        // reference path, never the float fallback, because token-batched
        // matmuls are always int8.
        let mut family = crate::kernel::nxgraph::Int8Family::new(
            crate::kernel::nxgraph_npu::NxNpuBackend::new(),
        );
        match model.run(&input_f32, &mut family) {
            Ok(output) => {
                let out_bytes = slice::from_raw_parts_mut(out, out_cap as usize);
                for (i, v) in output.iter().enumerate() {
                    out_bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
                if !out_output_len.is_null() {
                    *out_output_len = need_out as u32;
                }
                let (npu_mv, cpu_mv) = family.inner().matvec_counts();
                if !out_npu_matvecs.is_null() {
                    *out_npu_matvecs = npu_mv;
                }
                if !out_cpu_matvecs.is_null() {
                    *out_cpu_matvecs = cpu_mv;
                }
                0
            }
            Err(_) => -4,
        }
    }

    /// Return a bitmask of supported NPU precision data types.
    ///
    ///   bit 0 = INT4
    ///   bit 1 = INT8
    ///   bit 2 = INT16
    ///   bit 3 = FP16
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_npu_precision_caps() -> u32 {
        let mut npu = crate::drivers::npu::NpuBackend::auto_select();
        let _ = npu.probe();
        use crate::drivers::npu::NpuDevice;
        npu.precision_caps().0 as u32
    }

    /// Set the precision for subsequent ONNX inferences.
    ///
    /// Arguments are the TensorDataType codes:
    ///   0 = INT4, 1 = INT8, 2 = INT16, 3 = FP16
    ///
    /// Returns 0 on success, -1 if any code is invalid.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_npu_set_precision(
        input_dtype: u32,
        weight_dtype: u32,
        output_dtype: u32,
    ) -> i32 {
        use crate::drivers::npu::{TensorDataType, TensorPrecision};
        let input = match TensorDataType::from_hw_code(input_dtype) {
            Some(v) => v,
            None => return -1,
        };
        let weight = match TensorDataType::from_hw_code(weight_dtype) {
            Some(v) => v,
            None => return -1,
        };
        let output = match TensorDataType::from_hw_code(output_dtype) {
            Some(v) => v,
            None => return -1,
        };
        let prec = TensorPrecision {
            input,
            weight,
            output,
        };
        crate::kernel::onnx::set_inference_precision(prec);
        0
    }

    /// Get the current inference precision setting.
    ///
    /// Writes the three TensorDataType codes into the out pointers.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_npu_get_precision(
        out_input: *mut u32,
        out_weight: *mut u32,
        out_output: *mut u32,
    ) {
        let prec = crate::kernel::onnx::get_inference_precision();
        if !out_input.is_null() {
            *out_input = prec.input.to_hw_code();
        }
        if !out_weight.is_null() {
            *out_weight = prec.weight.to_hw_code();
        }
        if !out_output.is_null() {
            *out_output = prec.output.to_hw_code();
        }
    }

    // ── OpenVINO Runtime FFI (_openvino native module) ──────────────────────
    //
    // Surface mirrors the OpenVINO 2024.x C API: Core::read_model(path) returns
    // a model handle; Core::compile_model(model, device) returns a compiled
    // handle; create_infer_request(compiled) returns a request handle; the
    // request is driven by set_input → infer → get_output_size.
    //
    // All handles are u32 indices into static slot pools in kernel::openvino;
    // u32::MAX (returned as -1 in i32 form on error) signals failure.

    /// Read a model file into the OpenVINO cache.  Returns the model's cache
    /// handle (0-3) or -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_read_model(path: *const u8, path_len: u32) -> i32 {
        if path.is_null() {
            return -1;
        }
        if (path_len as usize) > crate::kernel::openvino::MODEL_PATH_MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "openvino_read_model",
                0,
            );
            return -1;
        }
        let path_bytes = slice::from_raw_parts(path, path_len as usize);
        let Ok(path_str) = core::str::from_utf8(path_bytes) else {
            return -1;
        };
        let core = crate::kernel::openvino::Core::new();
        match core.read_model(path_str) {
            Ok(model) => model.cache_handle as i32,
            Err(_) => -1,
        }
    }

    /// Compile a previously read model for a target device.  `device_code`
    /// uses the same enum encoding the Python bridge exposes:
    ///   0=CPU 1=NPU 2=AUTO 3=HETERO 4=MULTI
    /// Returns the compiled-model handle (0-7) or -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_compile_model(
        model_handle: u32,
        device_code: u32,
        hint_code: u32,
    ) -> i32 {
        let device = match device_code {
            0 => crate::kernel::openvino::Device::Cpu,
            1 => crate::kernel::openvino::Device::Npu,
            2 => crate::kernel::openvino::Device::Auto,
            3 => crate::kernel::openvino::Device::Hetero,
            4 => crate::kernel::openvino::Device::Multi,
            _ => return -1,
        };
        let hint = match hint_code {
            0 => crate::kernel::openvino::PerformanceHint::Latency,
            1 => crate::kernel::openvino::PerformanceHint::Throughput,
            2 => crate::kernel::openvino::PerformanceHint::CumulativeThroughput,
            _ => crate::kernel::openvino::PerformanceHint::Undefined,
        };
        let core = crate::kernel::openvino::Core::new();
        let Some(model) = core.model_from_handle(model_handle) else {
            return -1;
        };
        match core.compile_model(model, device, hint) {
            Ok(compiled) => compiled.compile_handle as i32,
            Err(_) => -1,
        }
    }

    /// Allocate an infer request bound to a compiled model.  Returns the
    /// request handle (0-7) or -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_create_request(compiled_handle: u32) -> i32 {
        let core = crate::kernel::openvino::Core::new();
        let Some(compiled) = core.compiled_from_handle(compiled_handle) else {
            return -1;
        };
        match crate::kernel::openvino::create_infer_request(&compiled) {
            Ok(handle) => handle as i32,
            Err(_) => -1,
        }
    }

    /// Bind input bytes to an infer request.  Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_set_input(
        request_handle: u32,
        input: *const u8,
        input_len: u32,
    ) -> i32 {
        if input.is_null() {
            return -1;
        }
        if (input_len as usize) > crate::kernel::openvino::OV_FFI_INPUT_MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                "openvino_set_input",
                0,
            );
            return -1;
        }
        let bytes = slice::from_raw_parts(input, input_len as usize);
        match crate::kernel::openvino::set_input_tensor(request_handle, bytes) {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    /// Run inference on a request.  Returns 0 on success and fills
    /// `out_device_code` (0=CPU 1=NPU 2=AUTO 3=HETERO 4=MULTI) and
    /// `out_output_len`.  Returns -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_infer(
        request_handle: u32,
        out_device_code: *mut u8,
        out_output_len: *mut u32,
        out_job_id: *mut u32,
    ) -> i32 {
        match crate::kernel::openvino::infer(request_handle) {
            Ok(stats) => {
                if !out_device_code.is_null() {
                    *out_device_code = match stats.backend_used {
                        crate::kernel::openvino::Device::Cpu => 0,
                        crate::kernel::openvino::Device::Npu => 1,
                        crate::kernel::openvino::Device::Auto => 2,
                        crate::kernel::openvino::Device::Hetero => 3,
                        crate::kernel::openvino::Device::Multi => 4,
                    };
                }
                if !out_output_len.is_null() {
                    *out_output_len = stats.output_len as u32;
                }
                if !out_job_id.is_null() {
                    *out_job_id = stats.job_id;
                }
                0
            }
            Err(_) => -1,
        }
    }

    /// Release an infer request slot.  Returns 1 on success, 0 if the
    /// handle was already free.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_release_request(request_handle: u32) -> i32 {
        if crate::kernel::openvino::release_infer_request(request_handle) {
            1
        } else {
            0
        }
    }

    /// Release a compiled-model slot.  Returns 1 on success, 0 if already free.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_release_compiled(compiled_handle: u32) -> i32 {
        if crate::kernel::openvino::release_compiled(compiled_handle) {
            1
        } else {
            0
        }
    }

    /// Free every OpenVINO cache slot.  Returns the number that were active.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_clear_all() -> u32 {
        crate::kernel::openvino::clear_all() as u32
    }

    /// Report the list of devices this build can dispatch to.  Writes a
    /// 5-byte bitmask into `out_mask`:
    ///   bit0 = CPU bit1 = NPU bit2 = AUTO bit3 = HETERO bit4 = MULTI
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ov_available_devices(out_mask: *mut u8) {
        if out_mask.is_null() {
            return;
        }
        let core = crate::kernel::openvino::Core::new();
        let mut mask = 0u8;
        for d in core.available_devices().iter().flatten() {
            mask |= match d {
                crate::kernel::openvino::Device::Cpu => 1 << 0,
                crate::kernel::openvino::Device::Npu => 1 << 1,
                crate::kernel::openvino::Device::Auto => 1 << 2,
                crate::kernel::openvino::Device::Hetero => 1 << 3,
                crate::kernel::openvino::Device::Multi => 1 << 4,
            };
        }
        *out_mask = mask;
    }

    // ── numpy hardware-accelerator FFI (_npaccel native module) ─────────────
    //
    // Each function operates on raw IEEE-754 float32 buffers (little-endian,
    // 4 bytes per element) so the Python bridge avoids per-element boxing.
    // On AArch64 the hot inner loops can use NEON SIMD; on other targets they
    // fall back to scalar Rust which is still faster than MicroPython loops.

    /// Dot product of two equal-length float32 buffers.
    /// Returns the result as a 32-bit float reinterpreted as u32 (bit-cast).
    /// Writes the f32 result into *out_bits (IEEE 754 bits).
    /// Returns 0 on success, -1 if lengths differ or pointers are null.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_np_dot(
        a: *const u8,
        a_len: u32,
        b: *const u8,
        b_len: u32,
        out_bits: *mut u32,
    ) -> i32 {
        if a.is_null() || b.is_null() || a_len != b_len || a_len % 4 != 0 {
            return -1;
        }
        let n = (a_len / 4) as usize;
        let af = core::slice::from_raw_parts(a as *const f32, n);
        let bf = core::slice::from_raw_parts(b as *const f32, n);
        let mut acc = 0.0f32;
        for i in 0..n {
            acc += af[i] * bf[i];
        }
        if !out_bits.is_null() {
            *out_bits = acc.to_bits();
        }
        0
    }

    /// Element-wise binary operation on two float32 buffers of equal length.
    /// op: 0=add  1=sub  2=mul  3=div
    /// out must point to a writable buffer of a_len bytes.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_np_elementwise(
        a: *const u8,
        b: *const u8,
        out: *mut u8,
        n_bytes: u32,
        op: u8,
    ) -> i32 {
        if a.is_null() || b.is_null() || out.is_null() || n_bytes % 4 != 0 {
            return -1;
        }
        let n = (n_bytes / 4) as usize;
        let af = core::slice::from_raw_parts(a as *const f32, n);
        let bf = core::slice::from_raw_parts(b as *const f32, n);
        let of = core::slice::from_raw_parts_mut(out as *mut f32, n);
        match op {
            0 => {
                for i in 0..n {
                    of[i] = af[i] + bf[i];
                }
            }
            1 => {
                for i in 0..n {
                    of[i] = af[i] - bf[i];
                }
            }
            2 => {
                for i in 0..n {
                    of[i] = af[i] * bf[i];
                }
            }
            3 => {
                for i in 0..n {
                    of[i] = af[i] / bf[i];
                }
            }
            _ => {
                return -1;
            }
        }
        0
    }

    /// Element-wise activation on a float32 buffer (in-place).
    /// act: 0=relu  1=tanh  2=sigmoid  3=abs  4=neg  5=sqrt
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_np_activate(data: *mut u8, n_bytes: u32, act: u8) -> i32 {
        if data.is_null() || n_bytes % 4 != 0 {
            return -1;
        }
        let n = (n_bytes / 4) as usize;
        let f = core::slice::from_raw_parts_mut(data as *mut f32, n);
        match act {
            0 => {
                for x in f.iter_mut() {
                    if *x < 0.0 {
                        *x = 0.0;
                    }
                }
            } // relu
            1 => {
                for x in f.iter_mut() {
                    // tanh
                    let e2 = libm_exp2(*x);
                    *x = (e2 - 1.0) / (e2 + 1.0);
                }
            }
            2 => {
                for x in f.iter_mut() {
                    // sigmoid
                    *x = 1.0 / (1.0 + libm_exp(-*x));
                }
            }
            3 => {
                for x in f.iter_mut() {
                    if *x < 0.0 {
                        *x = -*x;
                    }
                }
            } // abs
            4 => {
                for x in f.iter_mut() {
                    *x = -*x;
                }
            } // neg
            5 => {
                // sqrt
                for x in f.iter_mut() {
                    *x = if *x > 0.0 { libm_sqrt(*x) } else { 0.0 };
                }
            }
            _ => {
                return -1;
            }
        }
        0
    }

    /// Softmax (in-place, numerically stable).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_np_softmax(data: *mut u8, n_bytes: u32) -> i32 {
        if data.is_null() || n_bytes % 4 != 0 || n_bytes == 0 {
            return -1;
        }
        let n = (n_bytes / 4) as usize;
        let f = core::slice::from_raw_parts_mut(data as *mut f32, n);
        // Subtract max for numerical stability
        let mut max_v = f[0];
        for &v in f.iter() {
            if v > max_v {
                max_v = v;
            }
        }
        let mut sum = 0.0f32;
        for x in f.iter_mut() {
            *x = libm_exp(*x - max_v);
            sum += *x;
        }
        if sum > 0.0 {
            for x in f.iter_mut() {
                *x /= sum;
            }
        }
        0
    }

    /// Reduction over a float32 buffer.
    /// op: 0=sum  1=min  2=max  3=argmax  4=argmin  5=mean
    /// Writes f32 bits to *out_bits (reductions returning a float);
    /// for argmax/argmin writes the integer index as u32 to *out_bits.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_np_reduce(
        data: *const u8,
        n_bytes: u32,
        op: u8,
        out_bits: *mut u32,
    ) -> i32 {
        if data.is_null() || n_bytes % 4 != 0 || n_bytes == 0 {
            return -1;
        }
        let n = (n_bytes / 4) as usize;
        let f = core::slice::from_raw_parts(data as *const f32, n);
        let bits: u32 = match op {
            0 => {
                let s: f32 = f.iter().copied().fold(0.0, |a, x| a + x);
                s.to_bits()
            }
            1 => {
                let mut m = f[0];
                for &v in &f[1..] {
                    if v < m {
                        m = v;
                    }
                }
                m.to_bits()
            }
            2 => {
                let mut m = f[0];
                for &v in &f[1..] {
                    if v > m {
                        m = v;
                    }
                }
                m.to_bits()
            }
            3 => {
                let mut best_i = 0usize;
                let mut best_v = f[0];
                for (i, &v) in f.iter().enumerate() {
                    if v > best_v {
                        best_v = v;
                        best_i = i;
                    }
                }
                best_i as u32
            }
            4 => {
                let mut best_i = 0usize;
                let mut best_v = f[0];
                for (i, &v) in f.iter().enumerate() {
                    if v < best_v {
                        best_v = v;
                        best_i = i;
                    }
                }
                best_i as u32
            }
            5 => {
                let s: f32 = f.iter().copied().fold(0.0, |a, x| a + x);
                (s / n as f32).to_bits()
            }
            _ => {
                return -1;
            }
        };
        if !out_bits.is_null() {
            *out_bits = bits;
        }
        0
    }

    /// Clip a float32 buffer in-place.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_np_clip(
        data: *mut u8,
        n_bytes: u32,
        lo_bits: u32,
        hi_bits: u32,
    ) -> i32 {
        if data.is_null() || n_bytes % 4 != 0 {
            return -1;
        }
        let n = (n_bytes / 4) as usize;
        let f = core::slice::from_raw_parts_mut(data as *mut f32, n);
        let lo = f32::from_bits(lo_bits);
        let hi = f32::from_bits(hi_bits);
        for x in f.iter_mut() {
            if *x < lo {
                *x = lo;
            } else if *x > hi {
                *x = hi;
            }
        }
        0
    }

    // ── _skaccel — sklearn/skimage/scipy.sparse hot-path FFI ──────────────

    /// Read an inference-only host-exported sklearn model only after its NXSC
    /// detached signature verifies against ConfigVerify. A model changes the
    /// clinical configuration, so both acceptance and refusal emit ConfigChange
    /// evidence; the model body itself is never logged (SOC 2 CC8.1, IEC 81001-5-1).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_read_signed_model(
        path: *const u8,
        path_len: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
        out_len: *mut u32,
    ) -> i32 {
        const MAX_MODEL_BYTES: usize = 8 * 1024 * 1024;
        if path.is_null() || out_buf.is_null() || out_len.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsRead,
            "ffi_sklearn_model_read",
        ) {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let path_str = match core::str::from_utf8(rust_path) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let path_hash = crate::kernel::audit_path::path_hash(path_str);
        let sig_path = alloc::format!("{}.sig", path_str);
        if !path_is_safe(path_str)
            || !path_is_safe(&sig_path)
            || !crate::kernel::fs_acl::read_allowed(path_str)
            || !crate::kernel::fs_acl::read_allowed(&sig_path)
        {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "sklearn_model_load",
                path_hash,
            );
            return -1;
        }
        match crate::kernel::signed_conf::load_verified_with_cap(
            path_str,
            crate::kernel::security::KeyRole::ConfigVerify,
            MAX_MODEL_BYTES,
        ) {
            Ok(body) => {
                if body.len() > out_buf_len as usize {
                    return -2;
                }
                let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
                out[..body.len()].copy_from_slice(&body);
                *out_len = body.len() as u32;
                crate::kernel::audit::audit_log(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::ConfigChange,
                    "sklearn_model_load",
                    crate::kernel::audit::AuditResult::Success,
                    path_hash,
                );
                0
            }
            Err(_) => {
                crate::kernel::refusal_svc::refused(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::ConfigChange,
                    "sklearn_model_load",
                    path_hash,
                );
                -1
            }
        }
    }

    /// Record a successfully persisted device-trained model. The actual write
    /// has already passed the ordinary FsWrite capability and FS ACL gates.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_model_saved(path: *const u8, path_len: u32) -> i32 {
        if path.is_null() {
            return -1;
        }
        let rust_path = slice::from_raw_parts(path, path_len as usize);
        let Ok(path_str) = core::str::from_utf8(rust_path) else {
            return -1;
        };
        // The row must not be writable for a save that could not have
        // happened (2026-12-13 review): the script needs the right to write
        // there, and the file must exist.  A missing capability is audited as a denial.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::FsWrite,
            "ffi_skaccel_model_saved",
        ) || !path_is_safe(path_str)
            || !crate::kernel::fs_acl::write_allowed(path_str)
            || crate::kernel::fs::stat_path(path_str).is_err()
        {
            return -1;
        }
        crate::kernel::audit::audit_log(
            u32::MAX,
            crate::kernel::audit::AuditAction::ConfigChange,
            "sklearn_model_save",
            crate::kernel::audit::AuditResult::Success,
            crate::kernel::audit_path::path_hash(path_str),
        );
        0
    }

    // Buffer encoding:
    //   - float32 buffers are byte slices of length 4 * count
    //   - int32 buffers are byte slices of length 4 * count
    //   - All entry points return 0 on success and a negative error code on
    //     failure. Output buffers must be pre-allocated and zero-initialised
    //     by the caller; the function may overwrite all bytes.
    //
    // Phase 1 ships only sparse primitives; phases 2-9 append.

    /// CSR · dense matvec.
    /// Returns -1 on length mismatch, -2 on out-of-bounds index.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_csr_dense_matvec(
        data: *const u8,
        data_len: u32,
        indices: *const u8,
        indices_len: u32,
        indptr: *const u8,
        indptr_len: u32,
        x: *const u8,
        x_len: u32,
        y: *mut u8,
        y_len: u32,
    ) -> i32 {
        if data.is_null() || indices.is_null() || indptr.is_null() || x.is_null() || y.is_null() {
            return -1;
        }
        if data_len % 4 != 0
            || indices_len % 4 != 0
            || indptr_len % 4 != 0
            || x_len % 4 != 0
            || y_len % 4 != 0
        {
            return -1;
        }
        let data_s = core::slice::from_raw_parts(data as *const f32, (data_len / 4) as usize);
        let indices_s =
            core::slice::from_raw_parts(indices as *const i32, (indices_len / 4) as usize);
        let indptr_s = core::slice::from_raw_parts(indptr as *const i32, (indptr_len / 4) as usize);
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let y_s = core::slice::from_raw_parts_mut(y as *mut f32, (y_len / 4) as usize);
        match crate::kernel::skaccel::csr_dense_matvec(data_s, indices_s, indptr_s, x_s, y_s) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// CSR · dense matmat. `p` is the number of columns of X (and Y).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_csr_dense_matmat(
        data: *const u8,
        data_len: u32,
        indices: *const u8,
        indices_len: u32,
        indptr: *const u8,
        indptr_len: u32,
        x: *const u8,
        x_len: u32,
        p: u32,
        y: *mut u8,
        y_len: u32,
    ) -> i32 {
        if data.is_null() || indices.is_null() || indptr.is_null() || x.is_null() || y.is_null() {
            return -1;
        }
        if data_len % 4 != 0
            || indices_len % 4 != 0
            || indptr_len % 4 != 0
            || x_len % 4 != 0
            || y_len % 4 != 0
            || p == 0
        {
            return -1;
        }
        let data_s = core::slice::from_raw_parts(data as *const f32, (data_len / 4) as usize);
        let indices_s =
            core::slice::from_raw_parts(indices as *const i32, (indices_len / 4) as usize);
        let indptr_s = core::slice::from_raw_parts(indptr as *const i32, (indptr_len / 4) as usize);
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let y_s = core::slice::from_raw_parts_mut(y as *mut f32, (y_len / 4) as usize);
        match crate::kernel::skaccel::csr_dense_matmat(
            data_s, indices_s, indptr_s, x_s, p as usize, y_s,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// COO triples → CSR. m, n are the matrix shape.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_coo_to_csr(
        rows: *const u8,
        rows_len: u32,
        cols: *const u8,
        cols_len: u32,
        data: *const u8,
        data_len: u32,
        m: u32,
        n: u32,
        data_out: *mut u8,
        data_out_len: u32,
        indices_out: *mut u8,
        indices_out_len: u32,
        indptr_out: *mut u8,
        indptr_out_len: u32,
    ) -> i32 {
        if rows.is_null()
            || cols.is_null()
            || data.is_null()
            || data_out.is_null()
            || indices_out.is_null()
            || indptr_out.is_null()
        {
            return -1;
        }
        if rows_len % 4 != 0
            || cols_len % 4 != 0
            || data_len % 4 != 0
            || data_out_len % 4 != 0
            || indices_out_len % 4 != 0
            || indptr_out_len % 4 != 0
        {
            return -1;
        }
        let rows_s = core::slice::from_raw_parts(rows as *const i32, (rows_len / 4) as usize);
        let cols_s = core::slice::from_raw_parts(cols as *const i32, (cols_len / 4) as usize);
        let data_s = core::slice::from_raw_parts(data as *const f32, (data_len / 4) as usize);
        let data_o =
            core::slice::from_raw_parts_mut(data_out as *mut f32, (data_out_len / 4) as usize);
        let indices_o = core::slice::from_raw_parts_mut(
            indices_out as *mut i32,
            (indices_out_len / 4) as usize,
        );
        let indptr_o =
            core::slice::from_raw_parts_mut(indptr_out as *mut i32, (indptr_out_len / 4) as usize);
        match crate::kernel::skaccel::coo_to_csr(
            rows_s, cols_s, data_s, m as usize, n as usize, data_o, indices_o, indptr_o,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Logistic-regression gradient: grad_out = Σᵢ (sigmoid(Xᵢ·w) − yᵢ) · Xᵢ.
    /// Buffers are float32 byte slices. `n_features` is the feature count;
    /// `n_samples = x_len / 4 / n_features`.
    /// Returns -1 on length mismatch.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_logistic_grad(
        x: *const u8,
        x_len: u32,
        y: *const u8,
        y_len: u32,
        w: *const u8,
        w_len: u32,
        grad_out: *mut u8,
        grad_out_len: u32,
        n_features: u32,
    ) -> i32 {
        if x.is_null() || y.is_null() || w.is_null() || grad_out.is_null() {
            return -1;
        }
        if x_len % 4 != 0
            || y_len % 4 != 0
            || w_len % 4 != 0
            || grad_out_len % 4 != 0
            || n_features == 0
        {
            return -1;
        }
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let y_s = core::slice::from_raw_parts(y as *const f32, (y_len / 4) as usize);
        let w_s = core::slice::from_raw_parts(w as *const f32, (w_len / 4) as usize);
        let g_s =
            core::slice::from_raw_parts_mut(grad_out as *mut f32, (grad_out_len / 4) as usize);
        match crate::kernel::skaccel::logistic_grad(x_s, y_s, w_s, g_s, n_features as usize) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Decision-tree split finder. Scans every (feature, threshold) candidate
    /// for the subset `indices` and returns the (feature, threshold, gain)
    /// triple that maximises impurity reduction.
    ///
    /// Buffers:
    ///   x          — float32 row-major n_samples × n_features
    ///   y          — float32 length n_samples (continuous for regression,
    ///                integer-valued for classification)
    ///   indices    — i32 length k (subset of 0..n_samples for this node)
    ///   out_triple — 12-byte buffer: three u32 packed
    ///                  [0] = best_feature  (u32::MAX if no split)
    ///                  [1] = f32::to_bits(best_threshold)
    ///                  [2] = f32::to_bits(best_gain)
    ///   criterion  — 0 = Gini, 1 = entropy, 2 = MSE
    ///   n_classes  — class count (must be > 0 for criterion 0/1; ignored for 2)
    ///
    /// Returns -1 on length mismatch or invalid criterion, -2 on out-of-bounds
    /// index or class label.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_tree_best_split(
        x: *const u8,
        x_len: u32,
        y: *const u8,
        y_len: u32,
        indices: *const u8,
        indices_len: u32,
        n_features: u32,
        criterion: u8,
        n_classes: u32,
        out_triple: *mut u8,
        out_triple_len: u32,
    ) -> i32 {
        if x.is_null() || y.is_null() || indices.is_null() || out_triple.is_null() {
            return -1;
        }
        if x_len % 4 != 0 || y_len % 4 != 0 || indices_len % 4 != 0 || out_triple_len != 12 {
            return -1;
        }
        if n_features == 0 {
            return -1;
        }
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let y_s = core::slice::from_raw_parts(y as *const f32, (y_len / 4) as usize);
        let idx_s = core::slice::from_raw_parts(indices as *const i32, (indices_len / 4) as usize);
        // out_triple is exactly 3 u32 values
        let out_arr = &mut *(out_triple as *mut [u32; 3]);
        match crate::kernel::skaccel::tree_best_split(
            x_s,
            y_s,
            idx_s,
            n_features as usize,
            criterion,
            n_classes as usize,
            out_arr,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// One Lloyd iteration of k-means.
    ///
    /// Buffers:
    ///   x              — float32 row-major n_samples × n_features
    ///   centroids_in   — float32 row-major n_clusters × n_features
    ///   centroids_out  — float32 row-major n_clusters × n_features (written)
    ///   labels_out     — i32 length n_samples (cluster index per point; written)
    ///   inertia_out    — 4-byte buffer, set to f32::to_bits(total SSE)
    ///
    /// Returns -1 on length mismatch, -2 on out-of-bounds.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_kmeans_step(
        x: *const u8,
        x_len: u32,
        centroids_in: *const u8,
        centroids_in_len: u32,
        centroids_out: *mut u8,
        centroids_out_len: u32,
        labels_out: *mut u8,
        labels_out_len: u32,
        inertia_out: *mut u8,
        inertia_out_len: u32,
        n_features: u32,
        n_clusters: u32,
    ) -> i32 {
        if x.is_null()
            || centroids_in.is_null()
            || centroids_out.is_null()
            || labels_out.is_null()
            || inertia_out.is_null()
        {
            return -1;
        }
        if x_len % 4 != 0
            || centroids_in_len % 4 != 0
            || centroids_out_len % 4 != 0
            || labels_out_len % 4 != 0
            || inertia_out_len != 4
            || n_features == 0
            || n_clusters == 0
        {
            return -1;
        }
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let cin_s = core::slice::from_raw_parts(
            centroids_in as *const f32,
            (centroids_in_len / 4) as usize,
        );
        let cout_s = core::slice::from_raw_parts_mut(
            centroids_out as *mut f32,
            (centroids_out_len / 4) as usize,
        );
        let lbl_s =
            core::slice::from_raw_parts_mut(labels_out as *mut i32, (labels_out_len / 4) as usize);
        let in_arr = &mut *(inertia_out as *mut [u32; 1]);
        match crate::kernel::skaccel::kmeans_step(
            x_s,
            cin_s,
            cout_s,
            lbl_s,
            in_arr,
            n_features as usize,
            n_clusters as usize,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// One step of power-method SVD on a (centred) matrix.
    ///
    /// Buffers:
    ///   x          — float32 row-major n_samples × n_features
    ///   b          — float32 length n_features (read & written in place)
    ///   lambda_out — 4-byte buffer, f32::to_bits(λ ≈ b·X^TXb)
    ///
    /// Returns -1 on length mismatch.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_pca_power_iter(
        x: *const u8,
        x_len: u32,
        b: *mut u8,
        b_len: u32,
        lambda_out: *mut u8,
        lambda_out_len: u32,
        n_features: u32,
    ) -> i32 {
        if x.is_null() || b.is_null() || lambda_out.is_null() {
            return -1;
        }
        if x_len % 4 != 0 || b_len % 4 != 0 || lambda_out_len != 4 || n_features == 0 {
            return -1;
        }
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let b_s = core::slice::from_raw_parts_mut(b as *mut f32, (b_len / 4) as usize);
        let lambda_arr = &mut *(lambda_out as *mut [u32; 1]);
        match crate::kernel::skaccel::pca_power_iter(x_s, b_s, lambda_arr, n_features as usize) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Separable Gaussian blur on uint8 image with reflect padding.
    ///
    /// Buffers:
    ///   img_in  — uint8 row-major, length width * height
    ///   img_out — uint8 row-major, length width * height
    ///   kernel  — float32 1D kernel, odd length (sums to 1)
    ///
    /// Returns -1 on length mismatch.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_gauss_blur_u8(
        img_in: *const u8,
        img_in_len: u32,
        img_out: *mut u8,
        img_out_len: u32,
        width: u32,
        height: u32,
        kernel: *const u8,
        kernel_len: u32,
    ) -> i32 {
        if img_in.is_null() || img_out.is_null() || kernel.is_null() {
            return -1;
        }
        if kernel_len % 4 != 0 || width == 0 || height == 0 {
            return -1;
        }
        let img_in_s = core::slice::from_raw_parts(img_in, img_in_len as usize);
        let img_out_s = core::slice::from_raw_parts_mut(img_out, img_out_len as usize);
        let kernel_s = core::slice::from_raw_parts(kernel as *const f32, (kernel_len / 4) as usize);
        match crate::kernel::skaccel::gauss_blur_u8(
            img_in_s,
            img_out_s,
            width as usize,
            height as usize,
            kernel_s,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Sobel gradient magnitude on uint8 image.
    ///
    /// Buffers:
    ///   img_in  — uint8 row-major, length width * height
    ///   img_out — uint8 row-major, length width * height
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_sobel_u8(
        img_in: *const u8,
        img_in_len: u32,
        img_out: *mut u8,
        img_out_len: u32,
        width: u32,
        height: u32,
    ) -> i32 {
        if img_in.is_null() || img_out.is_null() {
            return -1;
        }
        if width == 0 || height == 0 {
            return -1;
        }
        let img_in_s = core::slice::from_raw_parts(img_in, img_in_len as usize);
        let img_out_s = core::slice::from_raw_parts_mut(img_out, img_out_len as usize);
        match crate::kernel::skaccel::sobel_u8(img_in_s, img_out_s, width as usize, height as usize)
        {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Otsu threshold from a 256-bin uint8 histogram.
    ///
    /// Buffers:
    ///   hist          — u32 length 256 (1024 bytes)
    ///   out_threshold — single u32 slot (4 bytes), value in 0..=255
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_otsu_from_hist(
        hist: *const u8,
        hist_len: u32,
        out_threshold: *mut u8,
        out_threshold_len: u32,
    ) -> i32 {
        if hist.is_null() || out_threshold.is_null() {
            return -1;
        }
        if hist_len != 256 * 4 || out_threshold_len != 4 {
            return -1;
        }
        let hist_arr = &*(hist as *const [u32; 256]);
        let out_arr = &mut *(out_threshold as *mut [u32; 1]);
        match crate::kernel::skaccel::otsu_from_hist(hist_arr, out_arr) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Bilinear warp on uint8 image with a 3×3 inverse mapping matrix.
    ///
    /// Buffers:
    ///   img_in  — uint8 row-major, length width * height
    ///   img_out — uint8 row-major, length width * height
    ///   matrix  — float32 length 9 (36 bytes), row-major 3×3 inverse warp
    ///
    /// Returns -1 on length mismatch.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_warp_bilinear_u8(
        img_in: *const u8,
        img_in_len: u32,
        img_out: *mut u8,
        img_out_len: u32,
        width: u32,
        height: u32,
        matrix: *const u8,
        matrix_len: u32,
    ) -> i32 {
        if img_in.is_null() || img_out.is_null() || matrix.is_null() {
            return -1;
        }
        if matrix_len != 9 * 4 || width == 0 || height == 0 {
            return -1;
        }
        let img_in_s = core::slice::from_raw_parts(img_in, img_in_len as usize);
        let img_out_s = core::slice::from_raw_parts_mut(img_out, img_out_len as usize);
        let matrix_s = core::slice::from_raw_parts(matrix as *const f32, 9);
        match crate::kernel::skaccel::warp_bilinear_u8(
            img_in_s,
            img_out_s,
            width as usize,
            height as usize,
            matrix_s,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Canny non-max suppression + double-threshold + hysteresis.
    ///
    /// Buffers:
    ///   magnitude — uint8 row-major, length width * height
    ///   direction — uint8 row-major, length width * height (values 0..=3)
    ///   edges_out — uint8 row-major, length width * height (filled with 0/255)
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_canny_nms_hyst(
        magnitude: *const u8,
        magnitude_len: u32,
        direction: *const u8,
        direction_len: u32,
        edges_out: *mut u8,
        edges_out_len: u32,
        width: u32,
        height: u32,
        low: u32,
        high: u32,
    ) -> i32 {
        if magnitude.is_null() || direction.is_null() || edges_out.is_null() {
            return -1;
        }
        if width == 0 || height == 0 || low > 255 || high > 255 {
            return -1;
        }
        let mag_s = core::slice::from_raw_parts(magnitude, magnitude_len as usize);
        let dir_s = core::slice::from_raw_parts(direction, direction_len as usize);
        let out_s = core::slice::from_raw_parts_mut(edges_out, edges_out_len as usize);
        match crate::kernel::skaccel::canny_nms_hyst(
            mag_s,
            dir_s,
            out_s,
            width as usize,
            height as usize,
            low as u8,
            high as u8,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// Marker-based watershed segmentation (8-connected priority flood).
    ///
    /// Buffers:
    ///   image      — uint8 row-major, length width * height (priority surface)
    ///   markers    — int32 row-major, length width * height
    ///                  > 0 = seeded label, ≤ 0 = unassigned
    ///   mask       — uint8 row-major, length 0 (no mask) or width * height
    ///                  != 0 = include pixel, 0 = exclude
    ///   labels_out — int32 row-major, length width * height (filled with labels)
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_watershed(
        image: *const u8,
        image_len: u32,
        markers: *const u8,
        markers_len: u32,
        mask: *const u8,
        mask_len: u32,
        labels_out: *mut u8,
        labels_out_len: u32,
        width: u32,
        height: u32,
    ) -> i32 {
        if image.is_null() || markers.is_null() || labels_out.is_null() {
            return -1;
        }
        // mask may be null IFF mask_len == 0 (no mask).
        if mask.is_null() && mask_len != 0 {
            return -1;
        }
        if width == 0 || height == 0 {
            return -1;
        }
        if markers_len % 4 != 0 || labels_out_len % 4 != 0 {
            return -1;
        }
        let img_s = core::slice::from_raw_parts(image, image_len as usize);
        let markers_s =
            core::slice::from_raw_parts(markers as *const i32, (markers_len / 4) as usize);
        let mask_s = if mask_len == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(mask, mask_len as usize)
        };
        let labels_s =
            core::slice::from_raw_parts_mut(labels_out as *mut i32, (labels_out_len / 4) as usize);
        match crate::kernel::skaccel::watershed(
            img_s,
            markers_s,
            mask_s,
            labels_s,
            width as usize,
            height as usize,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// One iteration of SLIC k-means clustering in joint (color, x, y) space.
    ///
    /// Buffers (all float32 unless noted):
    ///   pixels         — n_pixels × 5 (l, a, b, x, y), row-major
    ///   centroids_in   — n_segments × 5
    ///   centroids_out  — n_segments × 5 (overwritten with new means)
    ///   labels_out     — int32, length n_pixels (filled with cluster index)
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_slic_step(
        pixels: *const u8,
        pixels_len: u32,
        centroids_in: *const u8,
        centroids_in_len: u32,
        centroids_out: *mut u8,
        centroids_out_len: u32,
        labels_out: *mut u8,
        labels_out_len: u32,
        step: u32,
        compactness_bits: u32,
        width: u32,
        height: u32,
    ) -> i32 {
        if pixels.is_null()
            || centroids_in.is_null()
            || centroids_out.is_null()
            || labels_out.is_null()
        {
            return -1;
        }
        if width == 0 || height == 0 || step == 0 {
            return -1;
        }
        if pixels_len % 4 != 0
            || centroids_in_len % 4 != 0
            || centroids_out_len % 4 != 0
            || labels_out_len % 4 != 0
        {
            return -1;
        }
        let pixels_s = core::slice::from_raw_parts(pixels as *const f32, (pixels_len / 4) as usize);
        let cin_s = core::slice::from_raw_parts(
            centroids_in as *const f32,
            (centroids_in_len / 4) as usize,
        );
        let cout_s = core::slice::from_raw_parts_mut(
            centroids_out as *mut f32,
            (centroids_out_len / 4) as usize,
        );
        let labels_s =
            core::slice::from_raw_parts_mut(labels_out as *mut i32, (labels_out_len / 4) as usize);
        let compactness = f32::from_bits(compactness_bits);
        match crate::kernel::skaccel::slic_step(
            pixels_s,
            cin_s,
            cout_s,
            labels_s,
            step as usize,
            compactness,
            width as usize,
            height as usize,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    // ── Phase 9: 2-D FFT primitives for skimage.registration ─────────────────

    /// nexusai_skaccel_fft2_real(img_in, out_re, out_im, width, height) -> i32
    ///
    /// Forward 2-D FFT of a real-valued row-major float32 image.
    ///   img_in       — float32, length width * height
    ///   out_re,
    ///   out_im       — float32, length width * height (overwritten)
    ///   width,
    ///   height       — image dimensions; both must be powers of two
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_fft2_real(
        img_in: *const u8,
        img_in_len: u32,
        out_re: *mut u8,
        out_re_len: u32,
        out_im: *mut u8,
        out_im_len: u32,
        width: u32,
        height: u32,
    ) -> i32 {
        if img_in.is_null() || out_re.is_null() || out_im.is_null() {
            return -1;
        }
        if width == 0 || height == 0 {
            return -1;
        }
        if img_in_len % 4 != 0 || out_re_len % 4 != 0 || out_im_len % 4 != 0 {
            return -1;
        }
        let img_s = core::slice::from_raw_parts(img_in as *const f32, (img_in_len / 4) as usize);
        let re_s = core::slice::from_raw_parts_mut(out_re as *mut f32, (out_re_len / 4) as usize);
        let im_s = core::slice::from_raw_parts_mut(out_im as *mut f32, (out_im_len / 4) as usize);
        match crate::kernel::skaccel::fft2_real(img_s, re_s, im_s, width as usize, height as usize)
        {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// nexusai_skaccel_ifft2_real(in_re, in_im, out, width, height) -> i32
    ///
    /// Inverse 2-D FFT: complex input (split real/imag buffers), real output.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_ifft2_real(
        in_re: *const u8,
        in_re_len: u32,
        in_im: *const u8,
        in_im_len: u32,
        out: *mut u8,
        out_len: u32,
        width: u32,
        height: u32,
    ) -> i32 {
        if in_re.is_null() || in_im.is_null() || out.is_null() {
            return -1;
        }
        if width == 0 || height == 0 {
            return -1;
        }
        if in_re_len % 4 != 0 || in_im_len % 4 != 0 || out_len % 4 != 0 {
            return -1;
        }
        let re_s = core::slice::from_raw_parts(in_re as *const f32, (in_re_len / 4) as usize);
        let im_s = core::slice::from_raw_parts(in_im as *const f32, (in_im_len / 4) as usize);
        let out_s = core::slice::from_raw_parts_mut(out as *mut f32, (out_len / 4) as usize);
        match crate::kernel::skaccel::ifft2_real(re_s, im_s, out_s, width as usize, height as usize)
        {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    // ── Camera capture FFI ───────────────────────────────────────────────────

    /// Open the camera at `w × h` pixels, `fps` frames per second.
    /// Returns 0 on success, -1 if the resolution is unsupported.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_open(w: u32, h: u32, fps: u32) -> i32 {
        use crate::drivers::camera;
        if camera::by_script(|| camera::open(w as usize, h as usize, fps)) {
            0
        } else {
            -1
        }
    }

    /// Open camera explicitly using HDMI RX backend.
    /// Returns 0 on success, -1 when HDMI RX is unavailable or has no locked input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_open_hdmi(w: u32, h: u32, fps: u32) -> i32 {
        use crate::drivers::camera;
        if camera::by_script(|| camera::open_hdmi(w as usize, h as usize, fps)) {
            0
        } else {
            -1
        }
    }

    /// Open camera explicitly using the USB UVC (capture-dongle) backend.
    /// Returns 0 on success, -1 when no UVC device has claimed a controller.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_open_usb(w: u32, h: u32, fps: u32) -> i32 {
        use crate::drivers::camera;
        if camera::by_script(|| camera::open_usb(w as usize, h as usize, fps)) {
            0
        } else {
            -1
        }
    }

    /// Pin the USB camera backend to camera `k` (0 = xHCI port, 1 = EHCI
    /// high-speed path), the same selection as console `camera use`; a
    /// negative `k` = automatic. Returns 0, or -1 when no camera is there.
    /// One selection for the whole system: Python reads one USB camera at a
    /// time (2026-12-08).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_use_usb(k: i32) -> i32 {
        #[cfg(feature = "usb-uvc")]
        {
            let pick = usize::try_from(k).ok();
            if let Some(k) = pick {
                if !crate::drivers::usb_uvc::present(k) {
                    return -1;
                }
            }
            if crate::drivers::usb_uvc::select_by_script(pick) {
                return 0;
            }
        }
        let _ = k;
        -1
    }

    /// Take one FRESH frame from USB camera `k` without touching the
    /// selection or the other camera, so a script reads both cameras in one
    /// loop (2026-12-08; the kernel streams both at once, Python itself is
    /// single-threaded). The picture stays in the shared camera buffer until
    /// `nexusai_cam_usb_copy` or the next camera read. Returns its byte
    /// length, 0 when camera `k` has no new frame yet, -1 when it is absent.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_usb_grab(k: u32, out_w: *mut u32, out_h: *mut u32) -> i32 {
        #[cfg(feature = "usb-uvc")]
        {
            let k = k as usize;
            if !crate::drivers::usb_uvc::present(k) {
                return -1;
            }
            #[cfg(feature = "usb-host")]
            crate::drivers::usb_xhci::poll();
            let Some((frame, w, h)) = crate::drivers::camera::read_usb_frame_of(k) else {
                return 0;
            };
            crate::kernel::live_content::mark(crate::kernel::live_content::Kind::Video);
            if !out_w.is_null() {
                *out_w = w as u32;
            }
            if !out_h.is_null() {
                *out_h = h as u32;
            }
            return i32::try_from(frame.len()).unwrap_or(0);
        }
        #[allow(unreachable_code)]
        {
            let _ = (k, out_w, out_h);
            -1
        }
    }

    /// Copy the frame `nexusai_cam_usb_grab` left in the shared buffer.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_usb_copy(out: *mut u8, len: u32) {
        let src = crate::drivers::camera::frame_buf();
        let n = core::cmp::min(len as usize, src.len());
        if !out.is_null() {
            core::ptr::copy_nonoverlapping(src.as_ptr(), out, n);
        }
    }

    /// 1 when USB camera `k` is claimed, else 0.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_usb_present(k: u32) -> i32 {
        #[cfg(feature = "usb-uvc")]
        {
            return i32::from(crate::drivers::usb_uvc::present(k as usize));
        }
        #[allow(unreachable_code)]
        {
            let _ = k;
            0
        }
    }

    /// Return HDMI RX input-link status.
    /// 1 = connected+locked, 0 = unavailable/disconnected.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_hdmi_connected() -> i32 {
        if crate::drivers::camera::hdmi_connected() {
            1
        } else {
            0
        }
    }

    /// Capture the next frame into `out` (RGB888, packed).
    /// `out_w` / `out_h` receive the actual frame dimensions in pixels.
    /// Returns the number of bytes written, or -1 if the camera is not open.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_read(
        out: *mut u8,
        max_bytes: u32,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> i32 {
        use crate::drivers::camera;
        let frame = match camera::read_frame() {
            Some(f) => f,
            None => return -1,
        };
        // A camera / HDMI-in / UVC preview is live content (cert-sync fix
        // round 3, review I-A): no scheduled check-in freezes it.
        crate::kernel::live_content::mark(crate::kernel::live_content::Kind::Video);
        let info = match camera::info() {
            Some(i) => i,
            None => return -1,
        };
        let copy = core::cmp::min(frame.len(), max_bytes as usize);
        if !out.is_null() {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), out, copy);
        }
        if !out_w.is_null() {
            *out_w = info.width as u32;
        }
        if !out_h.is_null() {
            *out_h = info.height as u32;
        }
        copy as i32
    }

    /// Close the camera.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_close() {
        crate::drivers::camera::by_script(crate::drivers::camera::close);
    }

    /// Fill camera metadata into caller-supplied pointers.
    /// Returns 0 if the camera is open, -1 if closed.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_info(
        out_w: *mut u32,
        out_h: *mut u32,
        out_fps: *mut u32,
        out_frames: *mut u32,
        out_backend: *mut u8,
        backend_len: u32,
    ) -> i32 {
        use crate::drivers::camera;
        let inf = match camera::info() {
            Some(i) => i,
            None => return -1,
        };
        if !out_w.is_null() {
            *out_w = inf.width as u32;
        }
        if !out_h.is_null() {
            *out_h = inf.height as u32;
        }
        if !out_fps.is_null() {
            *out_fps = inf.fps;
        }
        if !out_frames.is_null() {
            *out_frames = inf.frames_captured;
        }
        if !out_backend.is_null() && backend_len > 0 {
            let name = camera::backend_name(inf.backend).as_bytes();
            let copy = core::cmp::min(name.len(), (backend_len - 1) as usize);
            core::ptr::copy_nonoverlapping(name.as_ptr(), out_backend, copy);
            *out_backend.add(copy) = 0; // null-terminate
        }
        0
    }

    /// The source behind the open camera (2026-12-17): the HDMI input's own
    /// size and rate, which `info()` does not show when the frames are
    /// scaled to an operator size. Returns 0, or -1 when no camera is open.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_src_info(
        out_w: *mut u32,
        out_h: *mut u32,
        out_fps: *mut u32,
    ) -> i32 {
        let Some(inf) = crate::drivers::camera::info() else {
            return -1;
        };
        if !out_w.is_null() {
            *out_w = u32::try_from(inf.src_width).unwrap_or(u32::MAX);
        }
        if !out_h.is_null() {
            *out_h = u32::try_from(inf.src_height).unwrap_or(u32::MAX);
        }
        if !out_fps.is_null() {
            *out_fps = inf.src_fps;
        }
        0
    }

    /// Device Python's view of the console's RAM-only `camera fit`,
    /// `camera follow` and `camera direct` settings (2026-12-17): `which` 0 =
    /// fit (0 contain, 1 cover, 2 stretch), 1 = follow, 2 = direct (0/1). A
    /// negative `value` only reads. Returns the setting after the call, -1
    /// for an unknown `which` or a value out of range, -2 for a change asked
    /// by a script acting for the agent (reads stay allowed; `follow` would
    /// let it change the screen mode, security review 2026-12-17). Nothing
    /// changes on an error.
    #[no_mangle]
    pub extern "C" fn nexusai_cam_setting(which: u32, value: i32) -> i32 {
        if value >= 0 && which <= 2 && super::script_origin_is_agent() {
            return -2;
        }
        use crate::kernel::cli::{CAMERA_DIRECT, CAMERA_FIT, CAMERA_FOLLOW};
        use core::sync::atomic::Ordering;
        match which {
            0 => {
                if value >= 0 {
                    let Ok(v) = u8::try_from(value) else {
                        return -1;
                    };
                    if v > 2 {
                        return -1;
                    }
                    CAMERA_FIT.store(v, Ordering::Relaxed);
                }
                i32::from(CAMERA_FIT.load(Ordering::Relaxed).min(2))
            }
            1 | 2 => {
                let flag = if which == 1 {
                    &CAMERA_FOLLOW
                } else {
                    &CAMERA_DIRECT
                };
                match value {
                    v if v < 0 => {}
                    0 | 1 => flag.store(value == 1, Ordering::Relaxed),
                    _ => return -1,
                }
                i32::from(flag.load(Ordering::Relaxed))
            }
            _ => -1,
        }
    }

    /// `camera.stream(frames)` (2026-12-17): the console's `camera stream`
    /// loop - screen follows the input, `camera fit`, the RGA2 receiver-to-
    /// screen path at the source's own rate - run from Python, which cannot
    /// copy 4K frames through the VM at 60 fps. Blocks until `frames` frames
    /// were shown or `q` / Ctrl-C at the console. Returns the frames shown,
    /// or -1 when no camera is open. A script acting for the agent streams
    /// with the screen mode left as it is (no `camera follow` switch).
    #[no_mangle]
    pub extern "C" fn nexusai_cam_stream(frames: u32) -> i32 {
        crate::kernel::live_content::mark(crate::kernel::live_content::Kind::Video);
        let may_switch_screen = !super::script_origin_is_agent();
        let mut uart = crate::drivers::uart::Uart::new();
        match crate::kernel::cli::camera_stream(frames, may_switch_screen, &mut uart) {
            Some(n) => i32::try_from(n).unwrap_or(i32::MAX),
            None => -1,
        }
    }

    /// `imshow(..., fit=...)` (2026-12-17): draw a packed RGB888 `w` x `h`
    /// frame on the whole screen placed by `fit` (0 contain, 1 cover, 2
    /// stretch, `img_ops::fit_rect`), the way `camera stream` does. The
    /// screen is cleared to black when the placement or the display mode
    /// changed, so the bars around a contained picture hold no stale
    /// pixels. Returns 0, -1 for a short buffer, -2 for a bad `fit` or an
    /// empty picture.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_display_frame_fit(
        ptr: *const u8,
        len: u32,
        w: u32,
        h: u32,
        fit: u32,
    ) -> i32 {
        use crate::kernel::img_ops::{fit_rect, Fit};
        let needed = (w as usize).saturating_mul(h as usize).saturating_mul(3);
        if ptr.is_null() || (len as usize) < needed {
            return -1;
        }
        let fit = match fit {
            0 => Fit::Contain,
            1 => Fit::Cover,
            2 => Fit::Stretch,
            _ => return -2,
        };
        let (dw, dh) = crate::drivers::vga::mode_dims();
        let Some(r) = fit_rect(w as usize, h as usize, dw, dh, fit) else {
            return -2;
        };
        // A new placement or display mode clears the screen once (clearing
        // every frame would flicker).
        let place = (r.x as u64 & 0xFFFF)
            | ((r.y as u64 & 0xFFFF) << 16)
            | ((r.w as u64 & 0xFFFF) << 32)
            | ((r.h as u64 & 0xFFFF) << 48);
        let gen = crate::drivers::vga::mode_generation();
        let moved = FIT_LAST_PLACE.swap(place, Ordering::Relaxed) != place;
        let remoded = FIT_LAST_GEN.swap(gen, Ordering::Relaxed) != gen;
        if (moved || remoded) && (r.w < dw || r.h < dh) {
            crate::drivers::vga::clear(0xFF00_0000);
        }
        let data = core::slice::from_raw_parts(ptr, needed);
        crate::drivers::vga::draw_rgb_frame_fit(data, w as usize, h as usize, &r);
        0
    }

    /// Display state for device Python's `display` module (2026-12-17):
    /// `out[0..4]` = screen width, height, refresh Hz (0 = unknown) and the
    /// mode generation (`vga::mode_generation`, changes on every mode
    /// change). Always 0.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_disp_info(out: *mut u32) -> i32 {
        if out.is_null() {
            return -1;
        }
        let (w, h) = crate::drivers::vga::mode_dims();
        let vals = [
            u32::try_from(w).unwrap_or(u32::MAX),
            u32::try_from(h).unwrap_or(u32::MAX),
            crate::drivers::vga::display_refresh_hz(),
            crate::drivers::vga::mode_generation() as u32,
        ];
        core::ptr::copy_nonoverlapping(vals.as_ptr(), out, vals.len());
        0
    }

    /// `display.modes()` (2026-12-17): what the HDMI0 monitor offers, the
    /// rows of `hdmi modes`. `link[0..3]` = version (0 DVI, 1 HDMI 1.4, 2
    /// HDMI 2.0), the highest pixel clock this output drives on it (kHz),
    /// scrambling supported (0/1). Each mode is 7 words in `rows`: width,
    /// height, refresh Hz, pixel clock kHz, VIC (0 = the monitor's own
    /// descriptor), usable (0 ok, 1 too fast for the link, 2 larger than
    /// 3840x2160, 3 too small), flags (bit 0 the monitor's preferred mode,
    /// bit 1 on the screen now, bit 2 what `max` picks, bit 3 what
    /// `preferred` picks). Returns the number of modes (at most
    /// `max_rows`), -1 when this build has no native HDMI output, -2 when
    /// the monitor's EDID did not answer.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_disp_modes(
        link: *mut u32,
        rows: *mut u32,
        max_rows: u32,
    ) -> i32 {
        #[cfg(all(
            any(feature = "display-native-rk3588", feature = "display-native-rk3588s"),
            feature = "soc-rk3588"
        ))]
        {
            use crate::drivers::dw_hdmi_qp_rk3588::HdmiVersion;
            use crate::drivers::edid_modes::{self, Policy, Unusable};
            use crate::drivers::hdmi_hotplug_rk3588 as hp;
            let Ok(rep) = hp::modes_report() else {
                return -2;
            };
            if !link.is_null() {
                let l = [
                    match rep.caps.version {
                        HdmiVersion::Dvi => 0,
                        HdmiVersion::Hdmi14 => 1,
                        HdmiVersion::Hdmi20 => 2,
                    },
                    rep.lim.max_pixclk_khz,
                    u32::from(rep.caps.scdc_present),
                ];
                core::ptr::copy_nonoverlapping(l.as_ptr(), link, l.len());
            }
            let list = rep.list.as_slice();
            let pick = |p| edid_modes::choose(list, &rep.lim, p).mode;
            let (max_pick, pref_pick) = (pick(Policy::Max), pick(Policy::Preferred));
            let n = list.len().min(max_rows as usize);
            if rows.is_null() {
                return -1;
            }
            for (i, m) in list[..n].iter().enumerate() {
                let usable = match edid_modes::check(m, &rep.lim) {
                    Ok(()) => 0,
                    Err(Unusable::TooFast) => 1,
                    Err(Unusable::TooLarge) => 2,
                    Err(Unusable::TooSmall) => 3,
                };
                let flags = u32::from(m.preferred)
                    | (u32::from(hp::is_current(m)) << 1)
                    | (u32::from(max_pick.as_ref() == Some(m)) << 2)
                    | (u32::from(pref_pick.as_ref() == Some(m)) << 3);
                let r = [
                    m.hact,
                    m.vact,
                    m.refresh_hz(),
                    m.pixclk_khz,
                    u32::from(m.vic),
                    usable,
                    flags,
                ];
                core::ptr::copy_nonoverlapping(r.as_ptr(), rows.add(i * 7), r.len());
            }
            return i32::try_from(n).unwrap_or(i32::MAX);
        }
        #[allow(unreachable_code)]
        {
            let _ = (link, rows, max_rows);
            -1
        }
    }

    /// `display.policy()` (2026-12-17): the HDMI0 output mode policy
    /// (`max`, `preferred`, `<W>x<H>[@<Hz>]`) into `out`. Returns its
    /// length, or -1 when this build has no native HDMI output.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_disp_policy(out: *mut u8, cap: u32) -> i32 {
        #[cfg(all(
            any(feature = "display-native-rk3588", feature = "display-native-rk3588s"),
            feature = "soc-rk3588"
        ))]
        {
            let mut txt = [0u8; 24];
            let n = crate::drivers::edid_modes::policy_text(
                crate::drivers::hdmi_hotplug_rk3588::policy(),
                &mut txt,
            );
            let n = n.min(cap as usize);
            if !out.is_null() {
                core::ptr::copy_nonoverlapping(txt.as_ptr(), out, n);
            }
            return i32::try_from(n).unwrap_or(-1);
        }
        #[allow(unreachable_code)]
        {
            let _ = (out, cap);
            -1
        }
    }

    /// `display.set_mode(policy)` (2026-12-17): the console's `hdmi mode
    /// <policy>` - set the HDMI0 output policy and re-probe (RAM-only; the
    /// re-probe keeps the previous mode when VOP2 does not latch the new
    /// one). Refused for a script acting for the agent: the screen may be
    /// showing a patient monitor, and a mode change blanks it for a moment.
    /// Returns 0, -1 no native HDMI output, -2 not a policy, -3 the
    /// re-probe failed, -4 refused (agent origin).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_disp_set_mode(text: *const u8, len: u32) -> i32 {
        if super::script_origin_is_agent() {
            return -4;
        }
        #[cfg(all(
            any(feature = "display-native-rk3588", feature = "display-native-rk3588s"),
            feature = "soc-rk3588"
        ))]
        {
            if text.is_null() {
                return -2;
            }
            let arg = core::slice::from_raw_parts(text, len as usize);
            let Some(p) = crate::drivers::edid_modes::parse_policy(arg) else {
                return -2;
            };
            crate::drivers::hdmi_hotplug_rk3588::set_policy(p);
            let mut uart = crate::drivers::uart::Uart::new();
            return if crate::drivers::hdmi_hotplug_rk3588::reprobe(&mut uart) {
                0
            } else {
                -3
            };
        }
        #[allow(unreachable_code)]
        {
            let _ = (text, len);
            -1
        }
    }

    // ── Second screen (`_display.screen2_*`, 2026-12-18) ─────────────────────
    //
    // `kernel::screen2`: the second HDMI output as an extended display an app
    // draws on.  Return codes shared by all: 0 ok, -1 no second output in
    // this build, -2 bad argument / picture shorter than its size, -3 the
    // switch failed, -4 refused (agent origin), -5 not an extended display
    // now.  Buffers are MicroPython heap pointers inside the kernel address
    // space; every draw clips in the pure leaf.

    fn scr2_rc(e: crate::kernel::screen2::Error) -> i32 {
        use crate::kernel::screen2::Error;
        match e {
            Error::NoDevice => -1,
            Error::BadPicture => -2,
            Error::Failed => -3,
            Error::NotExtended => -5,
        }
    }

    /// `out[0..3]` = mode (0 off, 1 mirror, 2 extend), width, height.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_scr2_info(out: *mut u32) -> i32 {
        match crate::kernel::screen2::info() {
            Ok((m, w, h)) => {
                if !out.is_null() {
                    let v = [m as u32, w as u32, h as u32];
                    core::ptr::copy_nonoverlapping(v.as_ptr(), out, 3);
                }
                0
            }
            Err(e) => scr2_rc(e),
        }
    }

    /// Switch the second output.  Refused for a script acting for the agent
    /// (same rule as `display.set_mode` and the `hdmi1` verb: what a monitor
    /// shows is switched by the operator).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_scr2_set_mode(mode: u32) -> i32 {
        if super::script_origin_is_agent() {
            return -4;
        }
        let Some(m) = crate::kernel::screen2::Mode::from_u32(mode) else {
            return -2;
        };
        match crate::kernel::screen2::set_mode(m) {
            Ok(()) => 0,
            Err(e) => scr2_rc(e),
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_scr2_fill(x: i32, y: i32, w: i32, h: i32, color: u32) -> i32 {
        match crate::kernel::screen2::fill_rect(
            i64::from(x),
            i64::from(y),
            i64::from(w),
            i64::from(h),
            color,
        ) {
            Ok(()) => 0,
            Err(e) => scr2_rc(e),
        }
    }

    /// `fit` != 0: scaled to the screen, shape kept (x, y ignored).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_scr2_blit(
        ptr: *const u8,
        len: u32,
        w: u32,
        h: u32,
        fmt: u32,
        x: i32,
        y: i32,
        fit: u32,
    ) -> i32 {
        let Some(fmt) = crate::kernel::screen2::Fmt::from_u32(fmt) else {
            return -2;
        };
        if ptr.is_null() {
            return -2;
        }
        let data = core::slice::from_raw_parts(ptr, len as usize);
        let r = if fit != 0 {
            crate::kernel::screen2::show(data, w as usize, h as usize, fmt)
        } else {
            crate::kernel::screen2::blit(
                data,
                w as usize,
                h as usize,
                fmt,
                i64::from(x),
                i64::from(y),
            )
        };
        match r {
            Ok(()) => 0,
            Err(e) => scr2_rc(e),
        }
    }

    /// Returns the x after the last glyph (>= 0 clamps), or a negative code.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_scr2_text(
        ptr: *const u8,
        len: u32,
        x: i32,
        y: i32,
        color: u32,
        scale: u32,
        end_x: *mut i32,
    ) -> i32 {
        if ptr.is_null() {
            return -2;
        }
        let Ok(s) = core::str::from_utf8(core::slice::from_raw_parts(ptr, len as usize)) else {
            return -2;
        };
        match crate::kernel::screen2::text(i64::from(x), i64::from(y), s, color, scale as usize) {
            Ok(e) => {
                if !end_x.is_null() {
                    *end_x = i32::try_from(e).unwrap_or(i32::MAX);
                }
                0
            }
            Err(e) => scr2_rc(e),
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_scr2_flip() -> i32 {
        match crate::kernel::screen2::flip() {
            Ok(()) => 0,
            Err(e) => scr2_rc(e),
        }
    }

    // ── Audio FFI (`_audio`) ─────────────────────────────────────────────────
    //
    // Playback and volume go through `kernel::audio_out`, the board-selected
    // codec facade `say` uses (2026-12-01: these called `audio_es8316`
    // directly, so on the Orange Pi 5B — an ES8388 on I2C6 — Python played
    // into a codec that is not fitted).  Capture and the state / headphone
    // queries: capture runs on both codecs (ES8388 since 2026-12-02);
    // state / headphone detect remain ES8316-only.
    // Buffers are MicroPython heap pointers inside the kernel address space.

    /// Probe the board's codec. Returns 1 if present, 0 otherwise.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_probe() -> i32 {
        i32::from(crate::kernel::audio_out::audio_probe())
    }

    /// Initialise the audio device. `bits` must be 16 or 24; `channels` 1 or 2.
    /// Returns 0 on success, -1 on invalid parameters or hardware failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_init(sample_rate: u32, channels: u32, bits: u32) -> i32 {
        if crate::kernel::audio_out::audio_init(sample_rate, channels as u8, bits as u8) {
            0
        } else {
            -1
        }
    }

    /// Return the audio state as an integer code:
    /// 0 = uninitialised, 1 = ready, 2 = playing, 3 = recording, 4 = error.
    /// On ES8388 boards (`codec-es8388`: the driver has no state query)
    /// always 0.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_state() -> u32 {
        #[cfg(not(feature = "codec-es8388"))]
        {
            drivers::audio_es8316::audio_state_code()
        }
        #[cfg(feature = "codec-es8388")]
        {
            0
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_play_start() -> i32 {
        if crate::kernel::audio_out::audio_play_start() {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_play_stop() -> i32 {
        if crate::kernel::audio_out::audio_play_stop() {
            0
        } else {
            -1
        }
    }

    /// Write PCM samples to the I2S TX FIFO. Returns the number of *frames*
    /// (samples per channel) actually written, or 0 if not currently playing
    /// / parameters invalid.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_write_samples(buf: *const u8, len: u32) -> i32 {
        if buf.is_null() || len == 0 {
            return 0;
        }
        let slice = slice::from_raw_parts(buf, len as usize);
        crate::kernel::audio_out::audio_write_samples(slice) as i32
    }

    /// 0 ok, -1 failed.  On the 5B: ES8388 onboard mic (2026-12-02,
    /// board-unverified).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_record_start() -> i32 {
        // Microphone policy first (2026-12-02): master switch, the script's
        // Microphone capability (signed grant for apps), agent rule.
        let cap = crate::kernel::sandbox::check(crate::kernel::sandbox::Capability::Microphone);
        let ambient =
            crate::kernel::sandbox::check(crate::kernel::sandbox::Capability::AmbientListen);
        // `pressed` = false: a script is not a press; push-to-talk needs a
        // person's key/tap within the window, else the AmbientListen grant.
        if crate::kernel::speech_policy::allow_capture(cap, ambient, false, "speech/python")
            .is_err()
        {
            return -3;
        }
        let ok = crate::kernel::audio_out::audio_record_start();
        if !ok {
            crate::kernel::speech_policy::capture_stopped();
        }
        if ok {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_record_stop() -> i32 {
        let ok = crate::kernel::audio_out::audio_record_stop();
        if ok {
            crate::kernel::speech_policy::capture_stopped();
            0
        } else {
            -1
        }
    }

    /// Drain captured PCM samples from the I2S RX FIFO into `buf`. Returns
    /// the number of bytes read (may be 0 when the FIFO is empty).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_read_samples(buf: *mut u8, max_bytes: u32) -> i32 {
        if buf.is_null() || max_bytes == 0 {
            return 0;
        }
        let slice = slice::from_raw_parts_mut(buf, max_bytes as usize);
        // Returns BYTES (2026-12-02; the C wrapper used to guess frames * 4,
        // which padded mono capture with stale bytes).
        #[cfg(not(feature = "codec-es8388"))]
        {
            drivers::audio_es8316::audio_read_sample_bytes(slice) as i32
        }
        #[cfg(feature = "codec-es8388")]
        {
            drivers::audio_es8388::audio_read_samples(slice) as i32
        }
    }

    /// Set DAC volume. 0 = 0 dB (max), 192 = -96 dB (min).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_set_volume(level: u32) -> i32 {
        if level > 255 {
            return -1;
        }
        if crate::kernel::audio_out::audio_set_volume(level as u8) {
            0
        } else {
            -1
        }
    }

    /// 1 if headphones are detected via the codec GPIO flag, 0 otherwise
    /// (always 0 on ES8388 boards: that driver does not read the board
    /// table's `hp_det` line).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_headphone_detected() -> i32 {
        #[cfg(not(feature = "codec-es8388"))]
        {
            i32::from(drivers::audio_es8316::audio_headphone_detected())
        }
        #[cfg(feature = "codec-es8388")]
        {
            0
        }
    }

    /// `_audio.say(text)`: on-device neural TTS (`tts_engine`, the console
    /// `say` path) to the headphone jack, loading the voice pack on first
    /// use. Returns the 48 kHz samples played (>= 0), or -1 invalid input,
    /// -2 voice pack unavailable, -3 synthesis/playback failed.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_say(text: *const u8, len: u32) -> i32 {
        use crate::kernel::tts_engine;
        if text.is_null() || len == 0 || len > 4096 {
            return -1;
        }
        let bytes = slice::from_raw_parts(text, len as usize);
        if core::str::from_utf8(bytes).is_err() {
            return -1;
        }
        if !tts_engine::is_loaded()
            && tts_engine::load_from_disk_blob(crate::arch::aarch64::counter_value()).is_err()
        {
            return -2;
        }
        let mut sink = crate::kernel::jack_sink::JackSink::new();
        match tts_engine::say(bytes, &mut sink, None) {
            Ok(n) => i32::try_from(n).unwrap_or(i32::MAX),
            Err(_) => -3,
        }
    }

    /// `_audio.say_live(text)` (2026-12-13): synthesise and QUEUE the audio,
    /// returning while it still plays (`speech_turn::say_live`).  1 = queued,
    /// 0 = live playback is not available here (the caller uses
    /// `_audio.say`), -1 invalid input, -2 voice pack unavailable,
    /// -3 synthesis failed (text longer than about three seconds of speech).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_say_live(text: *const u8, len: u32) -> i32 {
        if text.is_null() || len == 0 || len > 4096 {
            return -1;
        }
        let Ok(text) = core::str::from_utf8(slice::from_raw_parts(text, len as usize)) else {
            return -1;
        };
        match crate::kernel::speech_turn::say_live(text) {
            Ok(true) => 1,
            Ok(false) => 0,
            Err("say: voice pack unavailable") => -2,
            Err(_) => -3,
        }
    }

    extern "C" {
        /// The script's tick for the running `_audio.answer` / `_audio.listen`
        /// call (nexusai_mp.c): 0 = go on, non-zero = the tick raised.
        fn nexusai_audio_tick_c() -> i32;
    }

    /// `_audio.speaking()`: 1 while queued speech is still being played.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_live_speaking() -> i32 {
        i32::from(crate::kernel::speech_turn::live_speaking())
    }

    /// `_audio.wait()`: block until queued speech has been heard, then
    /// close the live stream (`speech_turn::live_finish`).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_live_finish() {
        crate::kernel::speech_turn::live_finish();
    }

    /// `_audio.answer(system, user, max_tokens, speak)` (2026-12-13): one
    /// answer from the LOCAL selected model, spoken phrase by phrase while it
    /// is generated (`speech_turn::answer_live`, the console `listen talk`
    /// path).  Writes the UTF-8 answer to `out` and returns its length, or
    /// -1 invalid input, -2 a remote model is active (words would leave the
    /// device), -3 no local model ready, -4 no answer.  Plain chat only; the
    /// text (possible PHI) is returned to the script and never logged.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_answer(
        sys_ptr: *const u8,
        sys_len: u32,
        user_ptr: *const u8,
        user_len: u32,
        max_tokens: u32,
        speak: i32,
        out: *mut u8,
        out_cap: u32,
    ) -> i32 {
        use crate::kernel::speech_turn::{answer_live_ctl, AnswerError};
        if sys_ptr.is_null() || user_ptr.is_null() || out.is_null() || out_cap == 0 || user_len == 0
        {
            return -1;
        }
        let (Ok(system), Ok(user)) = (
            core::str::from_utf8(slice::from_raw_parts(sys_ptr, sys_len as usize)),
            core::str::from_utf8(slice::from_raw_parts(user_ptr, user_len as usize)),
        ) else {
            return -1;
        };
        let out = slice::from_raw_parts_mut(out, out_cap as usize);
        let cap = (max_tokens as usize).clamp(1, 1024);
        // The script's tick (`_audio.answer(..., tick)`, 2026-12-14) runs
        // other Python tasks between two tokens; non-zero = it raised, stop.
        match answer_live_ctl(system, user, cap, out, speak != 0, &mut |_| {}, &mut || {
            nexusai_audio_tick_c() == 0
        }) {
            Ok((n, _)) => i32::try_from(n).unwrap_or(i32::MAX),
            Err(AnswerError::RemoteActive) => -2,
            Err(AnswerError::NoLocalModel) => -3,
            Err(AnswerError::NoAnswer) => -4,
        }
    }

    /// `_audio.listen(path)`: speech-to-text of a 16-bit PCM WAV file
    /// (`stt_engine::listen_file`: FS read ACL, 16 MiB cap, first 30 s).
    /// Writes UTF-8 text to `out` and returns its length, or a negative
    /// code: -1 invalid input, -2 no speech model loaded, -3 busy, -4 cannot
    /// read file, -5 unsupported WAV format, -6 not a WAV file, -7 not
    /// enough memory, -8 cancelled, -9 invalid speech pack, -10 this build
    /// has no `stt`, -11 output buffer too small. The transcript (possible
    /// PHI) is returned to the script only — never logged or audited.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_listen(
        path: *const u8,
        path_len: u32,
        out: *mut u8,
        out_cap: u32,
    ) -> i32 {
        if path.is_null() || path_len == 0 || out.is_null() || out_cap == 0 {
            return -1;
        }
        #[cfg(not(feature = "stt"))]
        {
            -10
        }
        #[cfg(feature = "stt")]
        {
            use crate::kernel::stt_engine::{listen_file, ListenError};
            // Same gates as `nexusai_fs_read_file` (security review
            // 2026-12-01: this path skipped them): the script's FsRead
            // capability and `path_is_safe` (sandbox scoping, dot-segment
            // and control-byte rejection), audited as denials.  Denials
            // return the generic "cannot read" code so a script cannot tell
            // a refused path from a missing one.  `listen_file` then applies
            // the operator FS ACL.
            if !crate::kernel::sandbox::check_or_audit(
                crate::kernel::sandbox::Capability::FsRead,
                "ffi_audio_listen",
            ) {
                return -4;
            }
            let Ok(p) = core::str::from_utf8(slice::from_raw_parts(path, path_len as usize)) else {
                return -1;
            };
            if !path_is_safe(p) {
                crate::kernel::refusal_svc::refused(
                    u32::MAX,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "stt_listen_py",
                    crate::kernel::audit_path::path_hash(p),
                );
                return -4;
            }
            let mut text = alloc::string::String::new();
            // Ctrl-C latched by the VM's console drain (busy_cancel_latch).
            let mut cancel = || crate::kernel::busy_cancel_latch::BUSY_CANCEL.take();
            let r = listen_file(p, &mut text, &mut cancel);
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::DataRead,
                "stt_listen_py",
                if r.is_ok() {
                    crate::kernel::audit::AuditResult::Success
                } else {
                    crate::kernel::audit::AuditResult::Failure
                },
                crate::kernel::audit_path::path_hash(p),
            );
            match r {
                Ok(_) => {
                    let t = text.trim().as_bytes();
                    if t.len() > out_cap as usize {
                        return -11;
                    }
                    core::ptr::copy_nonoverlapping(t.as_ptr(), out, t.len());
                    t.len() as i32
                }
                Err(e) => match e {
                    ListenError::NoModel => -2,
                    ListenError::Busy => -3,
                    ListenError::Read | ListenError::Disk => -4,
                    ListenError::Wav(crate::kernel::wav::WavError::UnsupportedFormat) => -5,
                    ListenError::Wav(_) => -6,
                    ListenError::NoMemory => -7,
                    ListenError::Cancelled => -8,
                    ListenError::BadPack | ListenError::BadBlob => -9,
                },
            }
        }
    }

    /// `_audio.listen(buffer, rate, channels)`: speech-to-text of audio in
    /// memory (live capture, 2026-12-02) — a whole WAV or raw 16-bit LE
    /// PCM.  No file is touched, so no FsRead gate applies; the bytes are
    /// the script's own.  Same return codes as `nexusai_audio_listen`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audio_listen_pcm(
        buf: *const u8,
        len: u32,
        rate: u32,
        channels: u32,
        out: *mut u8,
        out_cap: u32,
    ) -> i32 {
        if buf.is_null() || len == 0 || out.is_null() || out_cap == 0 || channels > 8 {
            return -1;
        }
        #[cfg(not(feature = "stt"))]
        {
            let _ = rate;
            -10
        }
        #[cfg(feature = "stt")]
        {
            use crate::kernel::stt_engine::{listen_pcm, ListenError};
            let pcm = slice::from_raw_parts(buf, len as usize);
            let mut text = alloc::string::String::new();
            let mut cancel = || {
                crate::kernel::busy_cancel_latch::BUSY_CANCEL.take() || nexusai_audio_tick_c() != 0
            };
            match listen_pcm(pcm, rate, channels as u16, &mut text, &mut cancel) {
                Ok(_) => {
                    let t = text.trim().as_bytes();
                    if t.len() > out_cap as usize {
                        return -11;
                    }
                    core::ptr::copy_nonoverlapping(t.as_ptr(), out, t.len());
                    t.len() as i32
                }
                Err(e) => match e {
                    ListenError::NoModel => -2,
                    ListenError::Busy => -3,
                    ListenError::Read | ListenError::Disk => -4,
                    ListenError::Wav(crate::kernel::wav::WavError::UnsupportedFormat) => -5,
                    ListenError::Wav(_) => -6,
                    ListenError::NoMemory => -7,
                    ListenError::Cancelled => -8,
                    ListenError::BadPack | ListenError::BadBlob => -9,
                },
            }
        }
    }

    // ── Display streaming FFI ────────────────────────────────────────────────

    /// Blit a packed RGB888 buffer to the centre of the screen.
    /// `len` must be ≥ `w * h * 3`.  Returns 0 on success, -1 on bad params.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_display_frame(
        ptr: *const u8,
        len: u32,
        w: u32,
        h: u32,
    ) -> i32 {
        let needed = (w as usize).saturating_mul(h as usize).saturating_mul(3);
        if ptr.is_null() || (len as usize) < needed {
            return -1;
        }
        let data = core::slice::from_raw_parts(ptr, needed);
        crate::kernel::video::stream_frame(data, w as usize, h as usize);
        0
    }

    /// Scan a raw MJPEG byte stream and display each JPEG frame as a
    /// colour-coded indicator tile.  Returns the number of frames found,
    /// or -1 on a null pointer.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_stream_mjpeg(ptr: *const u8, len: u32) -> i32 {
        if ptr.is_null() {
            return -1;
        }
        let data = core::slice::from_raw_parts(ptr, len as usize);
        crate::kernel::video::stream_mjpeg(data) as i32
    }

    /// Render the software 3D cube demo directly to the VGA framebuffer.
    /// Returns the number of frames rendered.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_sw_render_cube(frames: u32, fps: u32) -> u32 {
        crate::kernel::render3d::render_cube_demo(crate::kernel::render3d::DemoConfig {
            frames,
            fps,
        })
    }

    /// Probe guest-side virtio-gpu 3D submission support.
    /// Returns 1 when context create/destroy succeeds, 0 otherwise.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gpu_3d_probe() -> i32 {
        if crate::drivers::display_virtio_gpu::probe_3d_submission() {
            1
        } else {
            0
        }
    }

    /// Probe whether the guest can attach a GPU resource to a 3D context.
    /// Returns 1 when context/resource attach-detach succeeds, 0 otherwise.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gpu_3d_resource_probe() -> i32 {
        if crate::drivers::display_virtio_gpu::probe_3d_resource_pipeline() {
            1
        } else {
            0
        }
    }

    /// Query current virtio-gpu 3D state for Python bindings.
    /// Returns 0 on success.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gpu_3d_status(
        out_feature: *mut u8,
        feature_len: u32,
        out_capsets: *mut u32,
        out_guest_submit: *mut u32,
        out_virgl_capset: *mut u32,
        out_virgl_version: *mut u32,
        out_virgl_size: *mut u32,
    ) -> i32 {
        let feature = crate::drivers::display_virtio_gpu::last_3d_feature_status_label().as_bytes();
        if !out_feature.is_null() && feature_len > 0 {
            let copy = core::cmp::min(feature.len(), (feature_len - 1) as usize);
            core::ptr::copy_nonoverlapping(feature.as_ptr(), out_feature, copy);
            *out_feature.add(copy) = 0;
        }

        if !out_capsets.is_null() {
            *out_capsets = crate::drivers::display_virtio_gpu::capset_count();
        }
        if !out_guest_submit.is_null() {
            *out_guest_submit =
                if crate::drivers::display_virtio_gpu::driver_supports_3d_submission() {
                    1
                } else {
                    0
                };
        }
        if !out_virgl_capset.is_null() {
            *out_virgl_capset = crate::drivers::display_virtio_gpu::virgl_capset_id();
        }
        if !out_virgl_version.is_null() {
            *out_virgl_version = crate::drivers::display_virtio_gpu::virgl_capset_version();
        }
        if !out_virgl_size.is_null() {
            *out_virgl_size = crate::drivers::display_virtio_gpu::virgl_capset_size();
        }
        0
    }

    // ═══════════════════════════════════════════════════════════════════
    // OpenGL ES context – managed GL operations for Python
    // ═══════════════════════════════════════════════════════════════════

    /// Initialise the managed VirGL OpenGL context.
    /// Returns 0 on success, negative on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_init() -> i32 {
        crate::kernel::render3d::gl_init()
    }

    /// Shut down the managed OpenGL context & release resources.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_shutdown() {
        crate::kernel::render3d::gl_shutdown();
    }

    /// Returns 1 if the GL context is currently active.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_is_active() -> i32 {
        crate::kernel::render3d::gl_is_active() as i32
    }

    /// Set the clear colour (RGBA, each 0.0–1.0).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_clear_color(r: f32, g: f32, b: f32, a: f32) {
        crate::kernel::render3d::gl_clear_color(r, g, b, a);
    }

    /// Execute a clear.  mask: bit0 = colour, bit1 = depth.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_clear(mask: u32) {
        crate::kernel::render3d::gl_clear(mask);
    }

    /// Set the viewport.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_viewport(x: u32, y: u32, w: u32, h: u32) {
        crate::kernel::render3d::gl_viewport(x, y, w, h);
    }

    /// Draw vertex arrays.
    /// vertices: flat f32 buffer [x,y,z,w, r,g,b,a, ...] (8 floats per vertex)
    /// Returns number of vertices drawn, or negative on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_draw_arrays(
        mode: u32,
        vert_ptr: *const f32,
        vert_floats: u32,
    ) -> i32 {
        if vert_ptr.is_null() || vert_floats == 0 {
            return -1;
        }
        let verts = core::slice::from_raw_parts(vert_ptr, vert_floats as usize);
        crate::kernel::render3d::gl_draw_arrays(mode, verts)
    }

    /// Present the current frame.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_swap_buffers() {
        crate::kernel::render3d::gl_swap_buffers();
    }

    /// Get context width.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_get_width() -> u32 {
        crate::kernel::render3d::gl_get_width()
    }

    /// Get context height.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gl_get_height() -> u32 {
        crate::kernel::render3d::gl_get_height()
    }

    // ═══════════════════════════════════════════════════════════════════
    //  OpenGL ES 2.0 / 3.0 / 3.2 full API (backed by gles2.rs)
    // ═══════════════════════════════════════════════════════════════════

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_init() -> i32 {
        crate::kernel::gles2::gl_init()
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_shutdown() {
        crate::kernel::gles2::gl_shutdown();
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_is_active() -> i32 {
        crate::kernel::gles2::gl_is_active() as i32
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_error() -> u32 {
        crate::kernel::gles2::gl_get_error()
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_enable(cap: u32) {
        crate::kernel::gles2::gl_enable(cap);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_disable(cap: u32) {
        crate::kernel::gles2::gl_disable(cap);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_viewport(x: i32, y: i32, w: i32, h: i32) {
        crate::kernel::gles2::gl_viewport(x, y, w, h);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_scissor(x: i32, y: i32, w: i32, h: i32) {
        crate::kernel::gles2::gl_scissor(x, y, w, h);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_clear_color(r: f32, g: f32, b: f32, a: f32) {
        crate::kernel::gles2::gl_clear_color(r, g, b, a);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_clear(mask: u32) {
        crate::kernel::gles2::gl_clear(mask);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_blend_func(sfactor: u32, dfactor: u32) {
        crate::kernel::gles2::gl_blend_func(sfactor, dfactor);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_blend_func_separate(
        src_rgb: u32,
        dst_rgb: u32,
        src_a: u32,
        dst_a: u32,
    ) {
        crate::kernel::gles2::gl_blend_func_separate(src_rgb, dst_rgb, src_a, dst_a);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_blend_equation(mode: u32) {
        crate::kernel::gles2::gl_blend_equation(mode);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_blend_color(r: f32, g: f32, b: f32, a: f32) {
        crate::kernel::gles2::gl_blend_color(r, g, b, a);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_color_mask(r: u32, g: u32, b: u32, a: u32) {
        crate::kernel::gles2::gl_color_mask(r != 0, g != 0, b != 0, a != 0);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_depth_func(func: u32) {
        crate::kernel::gles2::gl_depth_func(func);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_depth_mask(flag: u32) {
        crate::kernel::gles2::gl_depth_mask(flag != 0);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_depth_rangef(n: f32, f: f32) {
        crate::kernel::gles2::gl_depth_rangef(n, f);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_stencil_func(func: u32, ref_val: i32, mask: u32) {
        crate::kernel::gles2::gl_stencil_func(func, ref_val, mask);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_stencil_op(sfail: u32, dpfail: u32, dppass: u32) {
        crate::kernel::gles2::gl_stencil_op(sfail, dpfail, dppass);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_stencil_mask(mask: u32) {
        crate::kernel::gles2::gl_stencil_mask(mask);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_cull_face(mode: u32) {
        crate::kernel::gles2::gl_cull_face(mode);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_front_face(mode: u32) {
        crate::kernel::gles2::gl_front_face(mode);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_line_width(w: f32) {
        crate::kernel::gles2::gl_line_width(w);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_polygon_offset(factor: f32, units: f32) {
        crate::kernel::gles2::gl_polygon_offset(factor, units);
    }

    // ── Shader / Program ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_create_shader(shader_type: u32) -> u32 {
        crate::kernel::gles2::gl_create_shader(shader_type)
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_delete_shader(shader: u32) {
        crate::kernel::gles2::gl_delete_shader(shader);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_shader_source(shader: u32, src: *const u8, len: u32) {
        if src.is_null() {
            return;
        }
        let bytes = core::slice::from_raw_parts(src, len as usize);
        if let Ok(s) = core::str::from_utf8(bytes) {
            crate::kernel::gles2::gl_shader_source(shader, s);
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_compile_shader(shader: u32) {
        crate::kernel::gles2::gl_compile_shader(shader);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_shaderiv(shader: u32, pname: u32) -> i32 {
        crate::kernel::gles2::gl_get_shaderiv(shader, pname)
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_create_program() -> u32 {
        crate::kernel::gles2::gl_create_program()
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_delete_program(program: u32) {
        crate::kernel::gles2::gl_delete_program(program);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_attach_shader(program: u32, shader: u32) {
        crate::kernel::gles2::gl_attach_shader(program, shader);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_link_program(program: u32) {
        crate::kernel::gles2::gl_link_program(program);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_use_program(program: u32) {
        crate::kernel::gles2::gl_use_program(program);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_programiv(program: u32, pname: u32) -> i32 {
        crate::kernel::gles2::gl_get_programiv(program, pname)
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_attrib_location(
        program: u32,
        name: *const u8,
        len: u32,
    ) -> i32 {
        if name.is_null() {
            return -1;
        }
        let s = core::str::from_utf8(core::slice::from_raw_parts(name, len as usize)).unwrap_or("");
        crate::kernel::gles2::gl_get_attrib_location(program, s)
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_uniform_location(
        program: u32,
        name: *const u8,
        len: u32,
    ) -> i32 {
        if name.is_null() {
            return -1;
        }
        let s = core::str::from_utf8(core::slice::from_raw_parts(name, len as usize)).unwrap_or("");
        crate::kernel::gles2::gl_get_uniform_location(program, s)
    }

    // ── Uniforms ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_uniform1f(loc: i32, v0: f32) {
        crate::kernel::gles2::gl_uniform1f(loc, v0);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_uniform2f(loc: i32, v0: f32, v1: f32) {
        crate::kernel::gles2::gl_uniform2f(loc, v0, v1);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_uniform3f(loc: i32, v0: f32, v1: f32, v2: f32) {
        crate::kernel::gles2::gl_uniform3f(loc, v0, v1, v2);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_uniform4f(loc: i32, v0: f32, v1: f32, v2: f32, v3: f32) {
        crate::kernel::gles2::gl_uniform4f(loc, v0, v1, v2, v3);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_uniform1i(loc: i32, v0: i32) {
        crate::kernel::gles2::gl_uniform1i(loc, v0);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_uniform_matrix4fv(
        loc: i32,
        count: i32,
        transpose: u32,
        ptr: *const f32,
    ) {
        if ptr.is_null() {
            return;
        }
        let n = (count as usize) * 16;
        let vals = core::slice::from_raw_parts(ptr, n);
        crate::kernel::gles2::gl_uniform_matrix4fv(loc, count, transpose != 0, vals);
    }

    // ── Buffer objects ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_gen_buffers(n: i32, ids: *mut u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let out = core::slice::from_raw_parts_mut(ids, n as usize);
        crate::kernel::gles2::gl_gen_buffers(n, out);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_delete_buffers(n: i32, ids: *const u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let s = core::slice::from_raw_parts(ids, n as usize);
        crate::kernel::gles2::gl_delete_buffers(s);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_bind_buffer(target: u32, buffer: u32) {
        crate::kernel::gles2::gl_bind_buffer(target, buffer);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_buffer_data(
        target: u32,
        size: u32,
        data: *const u8,
        usage: u32,
    ) {
        let d = if data.is_null() {
            None
        } else {
            Some(core::slice::from_raw_parts(data, size as usize))
        };
        crate::kernel::gles2::gl_buffer_data(target, size as usize, d, usage);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_buffer_sub_data(
        target: u32,
        offset: u32,
        size: u32,
        data: *const u8,
    ) {
        if data.is_null() {
            return;
        }
        let d = core::slice::from_raw_parts(data, size as usize);
        crate::kernel::gles2::gl_buffer_sub_data(target, offset as usize, d);
    }

    // ── Vertex attribs ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_enable_vertex_attrib_array(index: u32) {
        crate::kernel::gles2::gl_enable_vertex_attrib_array(index);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_disable_vertex_attrib_array(index: u32) {
        crate::kernel::gles2::gl_disable_vertex_attrib_array(index);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_vertex_attrib_pointer(
        index: u32,
        size: i32,
        type_: u32,
        normalized: u32,
        stride: i32,
        offset: u32,
    ) {
        crate::kernel::gles2::gl_vertex_attrib_pointer(
            index,
            size,
            type_,
            normalized != 0,
            stride,
            offset as usize,
        );
    }

    // ── Textures ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_gen_textures(n: i32, ids: *mut u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let out = core::slice::from_raw_parts_mut(ids, n as usize);
        crate::kernel::gles2::gl_gen_textures(n, out);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_delete_textures(n: i32, ids: *const u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let s = core::slice::from_raw_parts(ids, n as usize);
        crate::kernel::gles2::gl_delete_textures(s);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_bind_texture(target: u32, texture: u32) {
        crate::kernel::gles2::gl_bind_texture(target, texture);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_active_texture(unit: u32) {
        crate::kernel::gles2::gl_active_texture(unit);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_tex_image_2d(
        target: u32,
        level: i32,
        internal: u32,
        width: i32,
        height: i32,
        border: i32,
        format: u32,
        type_: u32,
        data: *const u8,
        data_len: u32,
    ) {
        let d = if data.is_null() {
            None
        } else {
            Some(core::slice::from_raw_parts(data, data_len as usize))
        };
        crate::kernel::gles2::gl_tex_image_2d(
            target, level, internal, width, height, border, format, type_, d,
        );
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_tex_parameteri(target: u32, pname: u32, param: u32) {
        crate::kernel::gles2::gl_tex_parameteri(target, pname, param);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_generate_mipmap(target: u32) {
        crate::kernel::gles2::gl_generate_mipmap(target);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_pixel_storei(pname: u32, param: i32) {
        crate::kernel::gles2::gl_pixel_storei(pname, param);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_read_pixels(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        format: u32,
        type_: u32,
        buf: *mut u8,
        buf_len: u32,
    ) {
        if buf.is_null() {
            return;
        }
        let out = core::slice::from_raw_parts_mut(buf, buf_len as usize);
        crate::kernel::gles2::gl_read_pixels(x, y, w, h, format, type_, out);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_bind_buffer_base(target: u32, index: u32, buffer: u32) {
        crate::kernel::gles2::gl_bind_buffer_base(target, index, buffer);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_dispatch_compute(x: u32, y: u32, z: u32) {
        crate::kernel::gles2::gl_dispatch_compute(x, y, z);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_memory_barrier(barriers: u32) {
        crate::kernel::gles2::gl_memory_barrier(barriers);
    }

    // ── Framebuffers ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_gen_framebuffers(n: i32, ids: *mut u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let out = core::slice::from_raw_parts_mut(ids, n as usize);
        crate::kernel::gles2::gl_gen_framebuffers(n, out);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_bind_framebuffer(target: u32, fb: u32) {
        crate::kernel::gles2::gl_bind_framebuffer(target, fb);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_framebuffer_texture_2d(
        target: u32,
        attachment: u32,
        tex_target: u32,
        texture: u32,
        level: i32,
    ) {
        crate::kernel::gles2::gl_framebuffer_texture_2d(
            target, attachment, tex_target, texture, level,
        );
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_check_framebuffer_status(target: u32) -> u32 {
        crate::kernel::gles2::gl_check_framebuffer_status(target)
    }

    // ── Renderbuffers ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_gen_renderbuffers(n: i32, ids: *mut u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let out = core::slice::from_raw_parts_mut(ids, n as usize);
        crate::kernel::gles2::gl_gen_renderbuffers(n, out);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_bind_renderbuffer(target: u32, rbo: u32) {
        crate::kernel::gles2::gl_bind_renderbuffer(target, rbo);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_renderbuffer_storage(
        target: u32,
        fmt: u32,
        w: i32,
        h: i32,
    ) {
        crate::kernel::gles2::gl_renderbuffer_storage(target, fmt, w, h);
    }

    // ── Draw calls ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_draw_arrays(mode: u32, first: i32, count: i32) {
        crate::kernel::gles2::gl_draw_arrays(mode, first, count);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_draw_elements(
        mode: u32,
        count: i32,
        type_: u32,
        offset: u32,
    ) {
        crate::kernel::gles2::gl_draw_elements(mode, count, type_, offset as usize);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_draw_arrays_instanced(
        mode: u32,
        first: i32,
        count: i32,
        instances: i32,
    ) {
        crate::kernel::gles2::gl_draw_arrays_instanced(mode, first, count, instances);
    }

    // ── VAOs (ES 3.0) ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_gen_vertex_arrays(n: i32, ids: *mut u32) {
        if ids.is_null() || n <= 0 {
            return;
        }
        let out = core::slice::from_raw_parts_mut(ids, n as usize);
        crate::kernel::gles2::gl_gen_vertex_arrays(n, out);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_bind_vertex_array(vao: u32) {
        crate::kernel::gles2::gl_bind_vertex_array(vao);
    }

    // ── Sync / present ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_flush() {
        crate::kernel::gles2::gl_flush();
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_finish() {
        crate::kernel::gles2::gl_finish();
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_swap_buffers() {
        crate::kernel::gles2::gl_swap_buffers();
    }

    // ── Query ──

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_integerv(pname: u32) -> i32 {
        crate::kernel::gles2::gl_get_integerv(pname)
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_screen_width() -> u32 {
        crate::kernel::gles2::gl_get_screen_width()
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_get_screen_height() -> u32 {
        crate::kernel::gles2::gl_get_screen_height()
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_clear_depthf(d: f32) {
        crate::kernel::gles2::gl_clear_depthf(d);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gles_clear_stencil(s: i32) {
        crate::kernel::gles2::gl_clear_stencil(s);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_demo_stream_open(w: u32, h: u32, fps: u32) -> i32 {
        if crate::kernel::video::demo_stream_open(w as usize, h as usize, fps) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_demo_stream_read(out: *mut u8, max_bytes: u32) -> i32 {
        if out.is_null() || max_bytes == 0 {
            return -1;
        }
        let out_buf = core::slice::from_raw_parts_mut(out, max_bytes as usize);
        match crate::kernel::video::demo_stream_read(out_buf) {
            Some(written) => written as i32,
            None => -1,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_demo_stream_close() {
        crate::kernel::video::demo_stream_close();
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_demo_stream_blit(x: u32, y: u32) -> i32 {
        if crate::kernel::video::demo_stream_blit(x as usize, y as usize) {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_stream_worker_has_frames() -> i32 {
        if crate::kernel::video::stream_worker_alive() {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_raw_stream_open(
        w: u32,
        h: u32,
        fps: u32,
        total_bytes: u32,
    ) -> i32 {
        if crate::kernel::video::raw_stream_open(w as usize, h as usize, fps, total_bytes as usize)
        {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_raw_stream_upload(
        offset: u32,
        ptr: *const u8,
        len: u32,
    ) -> i32 {
        if ptr.is_null() || len == 0 {
            return -1;
        }
        let data = core::slice::from_raw_parts(ptr, len as usize);
        if crate::kernel::video::raw_stream_upload(offset as usize, data) {
            len as i32
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_raw_stream_commit() -> i32 {
        if crate::kernel::video::raw_stream_commit() {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_raw_stream_close() {
        crate::kernel::video::raw_stream_close();
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_raw_stream_blit(x: u32, y: u32) -> i32 {
        if crate::kernel::video::demo_stream_blit(x as usize, y as usize) {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_stream_open(
        w: u32,
        h: u32,
        fps: u32,
        total_bytes: u32,
    ) -> i32 {
        if crate::kernel::video::mjpeg_stream_open(
            w as usize,
            h as usize,
            fps,
            total_bytes as usize,
        ) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_demo_stream_open(w: u32, h: u32, fps: u32) -> i32 {
        if crate::kernel::video::mjpeg_demo_stream_open(w as usize, h as usize, fps) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_stream_switch_to_demo(w: u32, h: u32, fps: u32) -> i32 {
        if crate::kernel::video::mjpeg_stream_switch_to_demo(w as usize, h as usize, fps) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_stream_upload(
        offset: u32,
        ptr: *const u8,
        len: u32,
    ) -> i32 {
        if ptr.is_null() || len == 0 {
            return -1;
        }
        let data = core::slice::from_raw_parts(ptr, len as usize);
        if crate::kernel::video::mjpeg_stream_upload(offset as usize, data) {
            len as i32
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_stream_commit() -> i32 {
        if crate::kernel::video::mjpeg_stream_commit() {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_stream_close() {
        crate::kernel::video::mjpeg_stream_close();
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mjpeg_stream_blit(x: u32, y: u32) -> i32 {
        if crate::kernel::video::demo_stream_blit(x as usize, y as usize) {
            1
        } else {
            0
        }
    }

    /// Query the active demo/MJPEG stream pixel dimensions.
    /// Writes width and height to the provided out-pointers.
    /// Returns 0 on success, -1 if no stream is active.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_demo_stream_dimensions(
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> i32 {
        let (w, h) = crate::kernel::video::demo_stream_dimensions();
        if w == 0 || h == 0 {
            return -1;
        }
        if !out_w.is_null() {
            *out_w = w;
        }
        if !out_h.is_null() {
            *out_h = h;
        }
        0
    }

    /// Query the current frame index of the active demo/raw/MJPEG worker stream.
    /// Returns -1 if no stream is active.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_demo_stream_frame_index() -> i32 {
        match crate::kernel::video::demo_stream_frame_index() {
            Some(frame_index) => frame_index as i32,
            None => -1,
        }
    }

    /// Generate a synthetic RGB888 demo frame directly into `out`.
    /// Returns the number of bytes written, or -1 on invalid params.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_cam_demo_frame(
        out: *mut u8,
        max_bytes: u32,
        w: u32,
        h: u32,
        frame_idx: u32,
    ) -> i32 {
        if out.is_null() || w == 0 || h == 0 {
            return -1;
        }

        let width = w as usize;
        let height = h as usize;
        let needed = width.saturating_mul(height).saturating_mul(3);
        if needed == 0 || needed > max_bytes as usize {
            return -1;
        }

        let frame = core::slice::from_raw_parts_mut(out, needed);
        let safe_width = core::cmp::max(1usize, width);
        let safe_height = core::cmp::max(1usize, height);

        let mut offset = 0usize;
        for y in 0..height {
            let g = ((y * 255) / safe_height) as u8;
            for x in 0..width {
                frame[offset] = ((x * 255) / safe_width) as u8;
                frame[offset + 1] = g;
                frame[offset + 2] = 100u8;
                offset += 3;
            }
        }

        let square_size = core::cmp::max(
            1usize,
            core::cmp::min(40usize, core::cmp::min(width, height)),
        );
        let travel = width.saturating_sub(square_size);
        let square_x = if travel == 0 {
            0usize
        } else {
            ((frame_idx as usize).wrapping_mul(18)) % travel
        };
        let square_y = height.saturating_sub(square_size) / 2;
        for row in 0..square_size {
            let y = square_y + row;
            if y >= height {
                break;
            }
            let row_start = (y * width + square_x) * 3;
            let row_end = core::cmp::min(row_start + square_size * 3, frame.len());
            let mut pixel = row_start;
            while pixel + 2 < row_end {
                frame[pixel] = 255u8;
                frame[pixel + 1] = 255u8;
                frame[pixel + 2] = 0u8;
                pixel += 3;
            }
        }

        needed as i32
    }

    fn active_ipv4_address() -> Option<[u8; 4]> {
        if crate::drivers::wifi_rk3588::is_connected() {
            if let Some(ip) = crate::drivers::wifi_rk3588::ip_address() {
                if ip != [0, 0, 0, 0] {
                    return Some(ip);
                }
            }
        }

        let net_ip = crate::kernel::net::our_ip();
        if net_ip != [0, 0, 0, 0] {
            return Some(net_ip);
        }

        let cell_ip = crate::drivers::cellular_modem::ip_address();
        if cell_ip != [0, 0, 0, 0] {
            return Some(cell_ip);
        }

        None
    }

    fn append_decimal_octet(out: &mut [u8; 15], len: &mut usize, mut value: u8) {
        if value >= 100 {
            out[*len] = b'0' + value / 100;
            *len += 1;
            value %= 100;
            out[*len] = b'0' + value / 10;
            *len += 1;
            out[*len] = b'0' + value % 10;
            *len += 1;
        } else if value >= 10 {
            out[*len] = b'0' + value / 10;
            *len += 1;
            out[*len] = b'0' + value % 10;
            *len += 1;
        } else {
            out[*len] = b'0' + value;
            *len += 1;
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_net_ip_address(out: *mut u8, max_len: u32) -> i32 {
        if out.is_null() {
            return -1;
        }
        let Some(ip) = active_ipv4_address() else {
            return 0;
        };

        let mut text = [0u8; 15];
        let mut len = 0usize;
        for index in 0..4 {
            if index > 0 {
                text[len] = b'.';
                len += 1;
            }
            append_decimal_octet(&mut text, &mut len, ip[index]);
        }

        if len > max_len as usize {
            return -1;
        }
        core::ptr::copy_nonoverlapping(text.as_ptr(), out, len);
        len as i32
    }

    // ── WiFi driver FFI (RK3588 platform) ────────────────────────────────────

    /// A script acting for the agent may read Wi-Fi state (scan, status,
    /// config, MAC) and, since 2026-12-30 (owner decision), join and leave
    /// a network without saving it.  It never powers the radio, changes
    /// its mode, saves or forgets a network (security review 2026-12-17
    /// for the rest; the console `wifi` verb has the same allowlist).
    #[cfg(feature = "wifi-rk3588")]
    fn wlan_agent_refused() -> bool {
        super::script_origin_is_agent()
    }

    /// The 5 Plus station is joined AND the stack holds an address that
    /// leaves the link - what MicroPython's `isconnected()` means.
    #[cfg(feature = "wifi-rk3588")]
    fn wlan_station_online() -> bool {
        crate::kernel::wifi_svc::info()
            .is_some_and(|i| i.phase == crate::kernel::wifi_ux::Phase::Connected)
            && crate::kernel::wifi_svc::has_address()
    }

    /// `_wlan.info()` (2026-12-20): the 5 Plus station at this moment,
    /// packed as phase(1) online(1) channel(1) rssi(1) bssid(6)
    /// ssid_len(1) ssid sec_len(1) security.  Returns the length, or -1
    /// without that station or with a short buffer.  Read-only: allowed
    /// for agent origin like `wifi status`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_wlan_info(buf: *mut u8, max_len: u32) -> i32 {
        let Some(i) = crate::kernel::wifi_svc::info() else {
            return -1;
        };
        let sec = i.security.as_bytes();
        let ssid = i.ssid();
        let need = 12 + ssid.len() + sec.len();
        if buf.is_null() || need > max_len as usize || sec.len() > 255 {
            return -1;
        }
        let out = slice::from_raw_parts_mut(buf, need);
        let online = i.phase == crate::kernel::wifi_ux::Phase::Connected
            && crate::kernel::wifi_svc::has_address();
        out[0] = i.phase.code();
        out[1] = u8::from(online);
        out[2] = i.channel;
        out[3] = i.rssi as u8;
        out[4..10].copy_from_slice(&i.bssid);
        out[10] = ssid.len() as u8;
        out[11..11 + ssid.len()].copy_from_slice(ssid);
        out[11 + ssid.len()] = sec.len() as u8;
        out[12 + ssid.len()..].copy_from_slice(sec);
        need as i32
    }

    /// `_wlan.wait(timeout_ms, had_password)` (2026-12-20): follow the join
    /// `_wlan.connect` started until it is online, failed or `timeout_ms`
    /// (60 s at most) passed.  Returns 0 online, 1 joined without an
    /// address, 2 failed, 3 timed out, -1 without the 5 Plus station; for
    /// 1..3 `msg` gets the console's sentence (NUL-terminated, never a
    /// password).  Runs the net stack and the DHCP client itself - a
    /// script that sleeps does not get an address (the nested pump never
    /// runs the discover).  Starts nothing, so it needs no gate of its own.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_wlan_wait(
        timeout_ms: u32,
        had_password: u32,
        msg: *mut u8,
        max_len: u32,
    ) -> i32 {
        use crate::kernel::wifi_svc::{Outcome, Waiter};
        let Some(mut w) = Waiter::new() else {
            return -1;
        };
        let limit = u64::from(timeout_ms.min(60_000));
        let outcome = loop {
            if let (_, Some(o)) = w.pass() {
                break o;
            }
            if w.elapsed_ms() >= limit {
                break Outcome::TimedOut;
            }
        };
        // A join started with `connect_save`: keep it now.  A script's own
        // call, so a legal place for the file write; nothing waits otherwise.
        if matches!(outcome, Outcome::Online | Outcome::NoAddress) {
            let _ = crate::kernel::wifi_svc::save_if_joined();
        }
        let (code, text) = match outcome {
            Outcome::Online => (0, ""),
            Outcome::NoAddress => (
                1,
                "joined, but the network gave no address (DHCP did not answer)",
            ),
            Outcome::Failed(key) => (2, crate::kernel::wifi_ux::why(key, had_password != 0)),
            Outcome::TimedOut => (3, "still trying; the join goes on"),
        };
        if !msg.is_null() && max_len > 0 {
            let n = text.len().min(max_len as usize - 1);
            core::ptr::copy_nonoverlapping(text.as_ptr(), msg, n);
            *msg.add(n) = 0;
        }
        code
    }

    /// Initialize WiFi hardware and power on the device.
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_init() -> i32 {
        // The 5 Plus station (2026-12-20) is brought up by the net stack at
        // boot: nothing to power here, so an agent-origin script may still
        // build the object it reads state through.
        if crate::kernel::wifi_svc::info().is_some() {
            return 0;
        }
        if wlan_agent_refused() {
            return -1;
        }
        match crate::drivers::wifi_rk3588::wifi_power_on() {
            Ok(()) => {
                crate::drivers::wifi_rk3588::sdio_init();
                0
            }
            Err(_) => -1,
        }
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_init() -> i32 {
        -1 // WiFi not supported on this platform
    }

    /// Set WiFi mode: 0=Off, 1=Station, 2=AP, 3=Station+AP.
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_set_mode(mode: u32) -> i32 {
        use crate::drivers::wifi_rk3588::WifiMode;
        if crate::kernel::wifi_svc::info().is_some() {
            // Station only: 1 = keep, 0 = leave the network (the
            // operator's act, as `wifi disconnect`); no access point mode.
            return match mode {
                1 => 0,
                0 if !wlan_agent_refused() => {
                    let _ = crate::kernel::wifi_svc::disconnect();
                    0
                }
                _ => -1,
            };
        }
        if wlan_agent_refused() {
            return -1;
        }
        let wifi_mode = match mode {
            0 => WifiMode::Off,
            1 => WifiMode::Station,
            2 => WifiMode::AccessPoint,
            3 => WifiMode::StaAp,
            _ => return -1,
        };
        crate::drivers::wifi_rk3588::set_mode(wifi_mode);
        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_set_mode(_mode: u32) -> i32 {
        -1
    }

    /// Scan for WiFi networks and pack results into a buffer.
    /// Format: ssid_len(1) + ssid(var) + bssid(6) + channel(1) + rssi(1) + security(1)
    /// Returns 0 on success, -1 on failure. Writes network count to `count`.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_scan(buf: *mut u8, max_len: u32, count: *mut u32) -> i32 {
        if buf.is_null() || count.is_null() {
            return -1;
        }

        let mut offset = 0usize;
        let mut written = 0u32;

        // The 5 Plus station: same record layout, from the real scan.
        let real = crate::kernel::wifi_svc::scan(&mut |n| {
            let len = usize::from(n.ssid_len);
            if offset + 1 + len + 9 > max_len as usize {
                return;
            }
            // Safety: the bound above keeps every write inside `buf`.
            unsafe {
                *buf.add(offset) = n.ssid_len;
                core::ptr::copy_nonoverlapping(n.ssid.as_ptr(), buf.add(offset + 1), len);
                core::ptr::copy_nonoverlapping(n.bssid.as_ptr(), buf.add(offset + 1 + len), 6);
                *buf.add(offset + len + 7) = n.channel;
                *buf.add(offset + len + 8) = n.rssi as u8;
                *buf.add(offset + len + 9) = n.security;
            }
            offset += len + 10;
            written += 1;
        });
        if real.is_some() {
            *count = written;
            return 0;
        }

        let networks = crate::drivers::wifi_rk3588::scan_networks();

        for net in networks.iter() {
            let ssid_bytes = net.ssid.as_bytes();
            let entry_size = 1 + ssid_bytes.len() + 6 + 1 + 1 + 1; // ssid_len + ssid + bssid + ch + rssi + sec

            if offset + entry_size > max_len as usize {
                break; // Buffer full
            }

            // Write SSID length
            *buf.add(offset) = ssid_bytes.len() as u8;
            offset += 1;

            // Write SSID
            core::ptr::copy_nonoverlapping(ssid_bytes.as_ptr(), buf.add(offset), ssid_bytes.len());
            offset += ssid_bytes.len();

            // Write BSSID (6 bytes)
            core::ptr::copy_nonoverlapping(net.bssid.as_ptr(), buf.add(offset), 6);
            offset += 6;

            // Write channel, RSSI, security
            *buf.add(offset) = net.channel;
            offset += 1;
            *buf.add(offset) = net.rssi as u8;
            offset += 1;
            *buf.add(offset) = net.security;
            offset += 1;

            written += 1;
        }

        *count = written;
        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_scan(
        _buf: *mut u8,
        _max_len: u32,
        count: *mut u32,
    ) -> i32 {
        if !count.is_null() {
            *count = 0;
        }
        -1
    }

    /// Connect to a WiFi network with SSID and password.
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_connect(ssid: *const u8, password: *const u8) -> i32 {
        wlan_join(ssid, password, false)
    }

    /// `_wlan.connect_save` (2026-12-30): as `connect`, and the network is
    /// kept for the next boots once `_wlan.wait` saw it joined - what a
    /// typed `wifi connect` does.  Same gates as `connect`.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_connect_save(
        ssid: *const u8,
        password: *const u8,
    ) -> i32 {
        wlan_join(ssid, password, true)
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_connect_save(
        _ssid: *const u8,
        _password: *const u8,
    ) -> i32 {
        -1
    }

    /// `_wlan.forget()`: remove the saved network.  1 removed, 0 none was
    /// saved, -1 refused or failed.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_wlan_forget() -> i32 {
        if super::script_origin_is_agent()
            || !crate::kernel::sandbox::check_or_audit(
                crate::kernel::sandbox::Capability::Wifi,
                "wlan_forget",
            )
        {
            return -1;
        }
        match crate::kernel::wifi_svc::forget() {
            Ok(had) => i32::from(had),
            Err(()) => -1,
        }
    }

    #[cfg(feature = "wifi-rk3588")]
    unsafe fn wlan_join(ssid: *const u8, password: *const u8, save: bool) -> i32 {
        // An agent's script joins and leaves a network since 2026-12-30
        // (owner decision), but never saves one: the network the device
        // returns to after a restart stays a person's or an app's choice.
        if ssid.is_null() || password.is_null() || (save && wlan_agent_refused()) {
            return -1;
        }

        // SBX-001 / CRITICAL #4: joining an attacker-controlled AP is both a
        // network event AND a configuration change.  Until 2026-12-30 only
        // `RbacChange` (never in the console script set) allowed it.  Owner
        // decision that day ("app full access to Bluetooth and Wi-Fi"): the
        // capability `Wifi`, which the console script set holds and a signed
        // app gets by grant, allows it too.  Agent origin is refused above.
        if !crate::kernel::sandbox::check(crate::kernel::sandbox::Capability::RbacChange)
            && !crate::kernel::sandbox::check_or_audit(
                crate::kernel::sandbox::Capability::Wifi,
                "wlan_connect",
            )
        {
            return -1;
        }

        // Read at most MAX bytes looking for the null terminator — prevents
        // unbounded memory reads on non-null-terminated buffers.
        const SSID_MAX: usize = 64; // IEEE 802.11: SSID ≤ 32 octets (+1 NUL + safety margin)
        const PASS_MAX: usize = 256; // WPA2-PSK: passphrase ≤ 63 ASCII chars
        let ssid_bytes = slice::from_raw_parts(ssid, SSID_MAX);
        let ssid_nul = match ssid_bytes.iter().position(|&b| b == 0) {
            Some(n) => n,
            None => return -1, // No null terminator within SSID_MAX — reject
        };
        let pw_bytes = slice::from_raw_parts(password, PASS_MAX);
        let pw_nul = match pw_bytes.iter().position(|&b| b == 0) {
            Some(n) => n,
            None => return -1, // No null terminator within PASS_MAX — reject
        };
        // The 5 Plus station: start the join (`_wlan.wait` follows it).
        // Same gates as above; the password goes to the station's RAM only.
        let (name, pass) = (&ssid_bytes[..ssid_nul], &pw_bytes[..pw_nul]);
        // A script the agent wrote may hold a password since 2026-12-30
        // (owner: "agent will have access to password for wifi and
        // bluetooth"; the review of the same day had refused it).  It then
        // stands in the model's own text: with the local model only
        // ("remote should not be allowed to access to password").
        if !pass.is_empty()
            && wlan_agent_refused()
            && crate::kernel::llm_remote::is_configured()
            && crate::kernel::llm_runtime::priority().allows_remote()
        {
            return -1;
        }
        let started = if save {
            crate::kernel::wifi_svc::connect_and_save(name, pass, false)
        } else {
            crate::kernel::wifi_svc::connect(name, pass, false)
        };
        match started {
            Some(true) => return 0,
            Some(false) => return -1,
            None => {}
        }
        let ssid_str = core::str::from_utf8(&ssid_bytes[..ssid_nul]).unwrap_or("");
        let pw_str = core::str::from_utf8(&pw_bytes[..pw_nul]).unwrap_or("");

        match crate::drivers::wifi_rk3588::connect_str(ssid_str, pw_str) {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_connect(_ssid: *const u8, _password: *const u8) -> i32 {
        -1
    }

    /// Disconnect from current WiFi network.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_disconnect() -> i32 {
        // The 5 Plus station: also for an agent's script (2026-12-30).
        if crate::kernel::wifi_svc::disconnect().is_some() {
            return 0;
        }
        if wlan_agent_refused() {
            return -1;
        }
        crate::drivers::wifi_rk3588::disconnect();
        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_disconnect() -> i32 {
        -1
    }

    /// Get WiFi status: mode and connection state.
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_status(mode: *mut u32, connected: *mut u32) -> i32 {
        use crate::drivers::wifi_rk3588::{get_mode, is_connected, WifiMode};

        if crate::kernel::wifi_svc::info().is_some() {
            if !mode.is_null() {
                *mode = 1;
            }
            if !connected.is_null() {
                *connected = u32::from(wlan_station_online());
            }
            return 0;
        }
        if !mode.is_null() {
            *mode = match get_mode() {
                WifiMode::Off => 0,
                WifiMode::Station => 1,
                WifiMode::AccessPoint => 2,
                WifiMode::StaAp => 3,
            };
        }

        if !connected.is_null() {
            *connected = if is_connected() { 1 } else { 0 };
        }

        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_status(mode: *mut u32, connected: *mut u32) -> i32 {
        if !mode.is_null() {
            *mode = 0;
        }
        if !connected.is_null() {
            *connected = 0;
        }
        -1
    }

    /// Check if connected to WiFi.
    /// Returns 1 if connected, 0 if not.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_is_connected() -> i32 {
        if crate::kernel::wifi_svc::info().is_some() {
            return i32::from(wlan_station_online());
        }
        if crate::drivers::wifi_rk3588::is_connected() {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_is_connected() -> i32 {
        0
    }

    /// Get network configuration: IP, gateway, netmask, DNS (4 bytes each).
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_network_config(
        ip: *mut u8,
        gateway: *mut u8,
        netmask: *mut u8,
        dns: *mut u8,
    ) -> i32 {
        if ip.is_null() || gateway.is_null() || netmask.is_null() || dns.is_null() {
            return -1;
        }

        if crate::kernel::wifi_svc::info().is_some() {
            // The stack's own configuration (DHCP or static).
            let c = crate::kernel::net::ipv4_config();
            core::ptr::copy_nonoverlapping(c.addr.as_ptr(), ip, 4);
            core::ptr::copy_nonoverlapping(c.gateway.unwrap_or([0; 4]).as_ptr(), gateway, 4);
            core::ptr::copy_nonoverlapping(c.netmask.as_ptr(), netmask, 4);
            core::ptr::copy_nonoverlapping(c.dns[0].unwrap_or([0; 4]).as_ptr(), dns, 4);
            return 0;
        }
        let config = crate::drivers::wifi_rk3588::get_network_config();
        core::ptr::copy_nonoverlapping(config.ip.as_ptr(), ip, 4);
        core::ptr::copy_nonoverlapping(config.gateway.as_ptr(), gateway, 4);
        core::ptr::copy_nonoverlapping(config.netmask.as_ptr(), netmask, 4);
        core::ptr::copy_nonoverlapping(config.dns.as_ptr(), dns, 4);
        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_network_config(
        _ip: *mut u8,
        _gateway: *mut u8,
        _netmask: *mut u8,
        _dns: *mut u8,
    ) -> i32 {
        -1
    }

    /// Get WiFi MAC address (6 bytes).
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_mac_address(mac: *mut u8) -> i32 {
        if mac.is_null() {
            return -1;
        }
        if let Some(i) = crate::kernel::wifi_svc::info() {
            core::ptr::copy_nonoverlapping(i.mac.as_ptr(), mac, 6);
            return 0;
        }
        let mac_bytes = crate::drivers::wifi_rk3588::mac_address();
        core::ptr::copy_nonoverlapping(mac_bytes.as_ptr(), mac, 6);
        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_mac_address(_mac: *mut u8) -> i32 {
        -1
    }

    /// Get WiFi chipset name.
    /// Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_chipset(name: *mut u8, max_len: u32) -> i32 {
        if name.is_null() || max_len == 0 {
            return -1;
        }

        let chipset_name = if crate::kernel::wifi_svc::info().is_some() {
            "RTL8852BE"
        } else {
            crate::drivers::wifi_rk3588::chipset_name()
        };
        let name_bytes = chipset_name.as_bytes();
        let copy = core::cmp::min(name_bytes.len(), (max_len - 1) as usize);
        core::ptr::copy_nonoverlapping(name_bytes.as_ptr(), name, copy);
        *name.add(copy) = 0; // null-terminate
        0
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_chipset(name: *mut u8, max_len: u32) -> i32 {
        if name.is_null() || max_len == 0 {
            return -1;
        }
        let stub = b"none";
        let copy = core::cmp::min(stub.len(), (max_len - 1) as usize);
        core::ptr::copy_nonoverlapping(stub.as_ptr(), name, copy);
        *name.add(copy) = 0;
        0
    }

    /// Print WiFi status to UART (debugging).
    #[no_mangle]
    #[cfg(feature = "wifi-rk3588")]
    pub unsafe extern "C" fn nexusai_wlan_print_status() {
        crate::drivers::wifi_rk3588::print_status_uart();
    }

    #[no_mangle]
    #[cfg(not(feature = "wifi-rk3588"))]
    pub unsafe extern "C" fn nexusai_wlan_print_status() {
        // No-op on platforms without WiFi
    }

    // ── Cellular modem FFI ───────────────────────────────────────────────────

    /// Initialize the cellular modem. Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_init() -> i32 {
        match crate::drivers::cellular_modem::init() {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_init() -> i32 {
        -1
    }

    /// Connect cellular data. Returns 0 on success, -1 on failure.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_connect() -> i32 {
        match crate::drivers::cellular_modem::connect() {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_connect() -> i32 {
        -1
    }

    /// Disconnect cellular data.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_disconnect() -> i32 {
        crate::drivers::cellular_modem::disconnect();
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_disconnect() -> i32 {
        -1
    }

    /// Check if cellular data is connected. Returns 1 if connected, 0 if not.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_is_connected() -> i32 {
        if crate::drivers::cellular_modem::is_connected() {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_is_connected() -> i32 {
        0
    }

    /// Get cellular status. Writes modem status to `status` and SIM type to `sim`.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_status(
        status_out: *mut u32,
        sim_out: *mut u32,
    ) -> i32 {
        use crate::drivers::cellular_modem::{ModemStatus, SimType};
        if !status_out.is_null() {
            *status_out = match crate::drivers::cellular_modem::status() {
                ModemStatus::Off => 0,
                ModemStatus::PoweringOn => 1,
                ModemStatus::SimReady => 2,
                ModemStatus::Searching => 3,
                ModemStatus::Registered => 4,
                ModemStatus::Connected => 5,
                ModemStatus::PdpActive => 6,
                ModemStatus::SimLocked => 7,
                ModemStatus::SimNotInserted => 8,
                ModemStatus::Error => 9,
            };
        }
        if !sim_out.is_null() {
            *sim_out = match crate::drivers::cellular_modem::sim_type() {
                SimType::Physical => 0,
                SimType::Esim => 1,
                SimType::None => 2,
            };
        }
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_status(
        status_out: *mut u32,
        sim_out: *mut u32,
    ) -> i32 {
        if !status_out.is_null() {
            *status_out = 0;
        }
        if !sim_out.is_null() {
            *sim_out = 2;
        }
        -1
    }

    /// Get signal strength in dBm. Returns the value directly.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_signal() -> i32 {
        crate::drivers::cellular_modem::signal_strength() as i32
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_signal() -> i32 {
        -999
    }

    /// Get IMEI. Writes null-terminated string to buf. Returns 0 on success.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_imei(buf: *mut u8, max_len: u32) -> i32 {
        if buf.is_null() || max_len == 0 {
            return -1;
        }
        let imei = crate::drivers::cellular_modem::imei();
        let copy = core::cmp::min(imei.len(), (max_len - 1) as usize);
        core::ptr::copy_nonoverlapping(imei.as_ptr(), buf, copy);
        *buf.add(copy) = 0;
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_imei(_buf: *mut u8, _max_len: u32) -> i32 {
        -1
    }

    /// Get ICCID. Writes null-terminated string to buf. Returns 0 on success.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_iccid(buf: *mut u8, max_len: u32) -> i32 {
        if buf.is_null() || max_len == 0 {
            return -1;
        }
        let iccid = crate::drivers::cellular_modem::iccid();
        let copy = core::cmp::min(iccid.len(), (max_len - 1) as usize);
        core::ptr::copy_nonoverlapping(iccid.as_ptr(), buf, copy);
        *buf.add(copy) = 0;
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_iccid(_buf: *mut u8, _max_len: u32) -> i32 {
        -1
    }

    /// Set APN. Returns 0 on success.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_set_apn(apn: *const u8) -> i32 {
        if apn.is_null() {
            return -1;
        }
        const APN_MAX: usize = 64;
        let bytes = core::slice::from_raw_parts(apn, APN_MAX);
        let nul = match bytes.iter().position(|&b| b == 0) {
            Some(n) => n,
            None => return -1,
        };
        let apn_str = core::str::from_utf8(&bytes[..nul]).unwrap_or("");
        crate::drivers::cellular_modem::set_apn_by_script(apn_str);
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_set_apn(_apn: *const u8) -> i32 {
        -1
    }

    /// Get network config (IP, gateway, DNS — 4 bytes each).
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_network_config(
        ip: *mut u8,
        gateway: *mut u8,
        dns: *mut u8,
    ) -> i32 {
        if ip.is_null() || gateway.is_null() || dns.is_null() {
            return -1;
        }
        let (i, g, d) = crate::drivers::cellular_modem::network_config();
        core::ptr::copy_nonoverlapping(i.as_ptr(), ip, 4);
        core::ptr::copy_nonoverlapping(g.as_ptr(), gateway, 4);
        core::ptr::copy_nonoverlapping(d.as_ptr(), dns, 4);
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_network_config(
        _ip: *mut u8,
        _gateway: *mut u8,
        _dns: *mut u8,
    ) -> i32 {
        -1
    }

    /// Get chipset name string.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_chipset(name: *mut u8, max_len: u32) -> i32 {
        if name.is_null() || max_len == 0 {
            return -1;
        }
        let cname = crate::drivers::cellular_modem::chipset_name();
        let bytes = cname.as_bytes();
        let copy = core::cmp::min(bytes.len(), (max_len - 1) as usize);
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), name, copy);
        *name.add(copy) = 0;
        0
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_chipset(name: *mut u8, max_len: u32) -> i32 {
        if name.is_null() || max_len == 0 {
            return -1;
        }
        let stub = b"none";
        let copy = core::cmp::min(stub.len(), (max_len - 1) as usize);
        core::ptr::copy_nonoverlapping(stub.as_ptr(), name, copy);
        *name.add(copy) = 0;
        0
    }

    /// Enter SIM PIN. Returns 0 on success.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_enter_pin(pin: *const u8) -> i32 {
        if pin.is_null() {
            return -1;
        }
        const PIN_MAX: usize = 8;
        let bytes = core::slice::from_raw_parts(pin, PIN_MAX);
        let nul = match bytes.iter().position(|&b| b == 0) {
            Some(n) => n,
            None => return -1,
        };
        let pin_str = core::str::from_utf8(&bytes[..nul]).unwrap_or("");
        if crate::drivers::cellular_modem::enter_pin(pin_str) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_enter_pin(_pin: *const u8) -> i32 {
        -1
    }

    /// Send SMS. Returns 0 on success.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_send_sms(
        number: *const u8,
        message: *const u8,
    ) -> i32 {
        if number.is_null() || message.is_null() {
            return -1;
        }
        const NUM_MAX: usize = 20;
        const MSG_MAX: usize = 160;
        let num_bytes = core::slice::from_raw_parts(number, NUM_MAX);
        let num_nul = match num_bytes.iter().position(|&b| b == 0) {
            Some(n) => n,
            None => return -1,
        };
        let msg_bytes = core::slice::from_raw_parts(message, MSG_MAX);
        let msg_nul = match msg_bytes.iter().position(|&b| b == 0) {
            Some(n) => n,
            None => return -1,
        };
        let num_str = core::str::from_utf8(&num_bytes[..num_nul]).unwrap_or("");
        let msg_str = core::str::from_utf8(&msg_bytes[..msg_nul]).unwrap_or("");
        if crate::drivers::cellular_modem::send_sms(num_str, msg_str) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_send_sms(
        _number: *const u8,
        _message: *const u8,
    ) -> i32 {
        -1
    }

    /// Get eSIM profile count.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_esim_count() -> i32 {
        crate::drivers::cellular_modem::esim_profile_count() as i32
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_esim_count() -> i32 {
        0
    }

    /// Activate an eSIM profile by index. Returns 0 on success.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_esim_activate(index: u32) -> i32 {
        if crate::drivers::cellular_modem::esim_activate_profile(index as usize) {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_esim_activate(_index: u32) -> i32 {
        -1
    }

    /// Print cellular status to UART.
    #[no_mangle]
    #[cfg(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    ))]
    pub unsafe extern "C" fn nexusai_cellular_print_status() {
        crate::drivers::cellular_modem::print_status();
    }

    #[no_mangle]
    #[cfg(not(any(
        feature = "modem-quectel",
        feature = "modem-simcom",
        feature = "modem-generic-at"
    )))]
    pub unsafe extern "C" fn nexusai_cellular_print_status() {
        // No-op
    }

    // ── tiny libm shims (compiler-rt not available in kernel) ────────────────
    #[inline(always)]
    fn libm_exp(x: f32) -> f32 {
        // Fast polynomial range-reduction: e^x ≈ 2^(x/ln2)
        // Good to ~6 ULP for |x| < 88
        if x > 88.0 {
            return f32::from_bits(0x7f800000);
        } // +inf
        if x < -88.0 {
            return 0.0;
        }
        let mut s = 1.0f32;
        let mut t = 1.0f32;
        let mut xn = x;
        for n in 1u32..=20 {
            t *= xn / n as f32;
            s += t;
            xn = x; // keep original
            if t < 1e-7 && t > -1e-7 {
                break;
            }
        }
        s
    }
    #[inline(always)]
    fn libm_exp2(x: f32) -> f32 {
        libm_exp(x * 2.0)
    } // e^(2x) used by tanh
    #[inline(always)]
    fn libm_sqrt(x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        let mut s = x;
        for _ in 0..24 {
            s = (s + x / s) * 0.5;
        }
        s
    }

    /// Write the active NPU backend name (null-terminated) into buf.
    /// Returns the number of bytes written (excluding the null terminator),
    /// or 0 if buf is null / too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_onnx_backend_name(buf: *mut u8, buf_len: u32) -> u32 {
        let name: &[u8] = {
            use crate::kernel::memory;
            if memory::ENABLE_RK3588_NPU_PROBE {
                b"rk3588-mmio"
            } else if memory::ENABLE_HAILO_NPU_PROBE {
                b"hailo-mmio-bridge"
            } else if memory::ENABLE_ETHOSU_NPU_PROBE {
                b"ethos-u-mmio"
            } else if memory::ENABLE_NVIDIA_NPU_PROBE {
                b"nvidia-nvdla-mmio"
            } else if memory::ENABLE_VENDOR_FW_NPU_PROBE {
                b"vendor-fw-mailbox"
            } else {
                b"stub-cpu"
            }
        };
        if buf.is_null() || buf_len == 0 {
            return 0;
        }
        let copy = core::cmp::min(name.len(), (buf_len - 1) as usize);
        core::ptr::copy_nonoverlapping(name.as_ptr(), buf, copy);
        *buf.add(copy) = 0; // null-terminate
        copy as u32
    }

    // ── GUI / Display FFI ────────────────────────────────────────────────────

    /// Returns screen width and height via out pointers.
    /// Returns 0 on success.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_screen_info(out_w: *mut u32, out_h: *mut u32) -> i32 {
        let st = crate::drivers::vga::status();
        if !out_w.is_null() {
            *out_w = st.mode_width as u32;
        }
        if !out_h.is_null() {
            *out_h = st.mode_height as u32;
        }
        0
    }

    /// Panel refresh rate in Hz (EDID-derived at boot, 60 default). Lets the
    /// GUI pace animation timers to the monitor.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_display_refresh_hz() -> u32 {
        crate::drivers::vga::display_refresh_hz()
    }

    /// Begin a batched frame (no flush until end_frame).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_begin_frame() {
        FRAME_RECT_COUNT = 0;
        crate::drivers::vga::begin_frame();
        auto_pointer_hide();
    }

    // ── Exact-rect frame presents ─────────────────────────────────────────
    // The dirty tracker is rows-only (no x-extent), so a partial redraw's
    // end_frame flushed FULL-WIDTH row bands — a card partial visually
    // refreshed a screen-wide stripe (the "whole screen refreshes" symptom
    // on the board). The partial pass registers each painted widget's
    // inflated rect here; end_frame then presents exactly those rects.
    const FRAME_RECT_CAP: usize = 32;
    static mut FRAME_RECTS: [(usize, usize, usize, usize); FRAME_RECT_CAP] =
        [(0, 0, 0, 0); FRAME_RECT_CAP];
    static mut FRAME_RECT_COUNT: usize = 0;

    /// Register a rect to present at end_frame. Overflow (>32 rects) falls
    /// back to the legacy full-band flush — never drops pixels.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_frame_rect(x: u32, y: u32, w: u32, h: u32) {
        if FRAME_RECT_COUNT < FRAME_RECT_CAP {
            FRAME_RECTS[FRAME_RECT_COUNT] = (x as usize, y as usize, w as usize, h as usize);
        }
        // Saturate one past the cap: end_frame sees "overflowed" and uses
        // the full-band path.
        FRAME_RECT_COUNT = (FRAME_RECT_COUNT + 1).min(FRAME_RECT_CAP + 1);
    }

    /// Set once at least one `_gui.end_frame()` has presented pixels during
    /// the current MicroPython exec turn.  The exec epilogue
    /// (`micropython_impl::maybe_restore_logo_after_exec`) reads this to
    /// decide whether the boot-logo screen must be restored on exit — a
    /// pure-compute script never presents a frame and leaves the display
    /// alone.
    static GUI_FRAME_PRESENTED: AtomicBool = AtomicBool::new(false);

    /// Set by gui.py (`_gui.set_background_active`) while a background GUI
    /// app is installed for the keep-alive poll.  The exec epilogue must NOT
    /// restore the logo while one is active — the background app still owns
    /// the screen and the poll keeps repainting it.
    static BG_GUI_APP_ACTIVE: AtomicBool = AtomicBool::new(false);

    pub fn gui_frame_presented() -> bool {
        GUI_FRAME_PRESENTED.load(Ordering::Acquire)
    }

    pub fn reset_gui_frame_presented() {
        GUI_FRAME_PRESENTED.store(false, Ordering::Release);
    }

    pub fn background_gui_app_active() -> bool {
        BG_GUI_APP_ACTIVE.load(Ordering::Acquire)
    }

    /// `_gui.set_background_active(bool)` — gui.py `run_background()` /
    /// `_finish_loop()` keep-alive ownership flag (see BG_GUI_APP_ACTIVE).
    /// `_gui.do_not_interrupt(flag)` (cert-sync fix round 3, 2026-11-26,
    /// review I-A): the app declares that no scheduled background job may
    /// hold core 0 under it (a recording, a procedure step), beyond the live
    /// content the kernel detects itself.  Cleared when the script ends.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_set_do_not_interrupt(on: i32) {
        crate::kernel::live_content::set_do_not_interrupt(on != 0);
    }

    /// `_gui.persistence_state()` (degraded-review I-2, 2026-11-27): 0
    /// persistent, 1 storage OFF (degraded), 2 reboot required after the
    /// operator's format, 3 volatile by design (`persistence_policy::code`).
    /// gui.py shows the indicator in its window title bars and a one-time
    /// toast; the saves themselves are refused in the kernel (`fs_acl`).
    #[no_mangle]
    pub extern "C" fn nexusai_gui_persistence_state() -> i32 {
        i32::from(crate::kernel::persistence_policy::code(
            crate::kernel::fs::persist_state(),
        ))
    }

    /// `_gui.mark_live_video()` (Plan D final wave, fix3 review m-7,
    /// 2026-11-26): a gui.py `VideoPlayer` served a frame (file playback,
    /// camera, native blit) — the `Video` live-content stamp `ui_engine`
    /// sets for its own video panes, so a scheduled check-in never starts
    /// under a playing gui.py video.
    #[no_mangle]
    pub extern "C" fn nexusai_gui_mark_live_video() {
        crate::kernel::live_content::mark(crate::kernel::live_content::Kind::Video);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_set_background_active(active: i32, apps_left: i32) {
        BG_GUI_APP_ACTIVE.store(active != 0, Ordering::Release);
        // Background-poll taint (2026-11-04 hw-bus fix round 2).  No handle
        // teardown here: gui.py calls this with 0 on EVERY loop exit
        // (foreground `App.run()` too), mid-script; `machine` handles are
        // released by the exec epilogue once no background app survives.
        let agent = super::script_origin_is_agent();
        super::bg_remote_note(active != 0, u32::try_from(apps_left).unwrap_or(u32::MAX));
        super::bg_taint_apply(if active != 0 {
            crate::kernel::hw_bus_policy::BgEvent::Activated { agent }
        } else {
            crate::kernel::hw_bus_policy::BgEvent::Deactivated {
                agent,
                apps_left: u32::try_from(apps_left).unwrap_or(u32::MAX),
            }
        });
    }

    /// End a batched frame — flushes to screen. If the frame registered
    /// exact rects (partial pass), present only those.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_end_frame() {
        GUI_FRAME_PRESENTED.store(true, Ordering::Release);
        // A presented GUI frame invalidates the logo-restore recency guard:
        // exit → re-enter → exit within the 2 s dedupe window must still
        // replay the logo on the second exit (2026-10-27).
        crate::drivers::vga::note_gui_frame_presented();
        let n = FRAME_RECT_COUNT;
        FRAME_RECT_COUNT = 0;
        // 2026-12-18 (owner, monitoring screen on the board: "the cursor
        // disappears when moving"): the software pointer goes INTO the frame
        // before it is presented.  It used to be drawn after the present, as
        // a present of its own.  Under the page-flip chain every present is
        // a flip, so each frame of a screen that redraws all the time (the
        // waveforms) was first shown WITHOUT the pointer - begin_frame took
        // it off the canvas - for at least one refresh, and the pointer only
        // came back with the next flip.  The kernel's own modeset drives VP0,
        // where the VOP2 cursor plane (VP2 only) does not come up, so this
        // is the path on a 4K screen since 4K became the default.
        let pointer = auto_pointer_compose();
        if n > 0 && n <= FRAME_RECT_CAP {
            let mut rects = [(0usize, 0usize, 0usize, 0usize); FRAME_RECT_CAP + 1];
            rects[..n].copy_from_slice(&FRAME_RECTS[..n]);
            let mut m = n;
            if let Some(rect) = pointer {
                rects[m] = rect;
                m += 1;
            }
            crate::drivers::vga::end_frame_rects(&rects[..m]);
        } else {
            crate::drivers::vga::end_frame();
        }
        if pointer.is_none() {
            // Hardware cursor plane (or no pointer up): as before.
            auto_pointer_show();
        }
    }

    // ── Native hover hit-test registry ────────────────────────────────────
    // The Python hover hit-test walked the widget tree in bytecode on every
    // mouse move (GUIPERF curhov 60-118 ms/window). Layout is stable between
    // full redraws, so Python rebuilds this flat rect registry once per full
    // redraw and the per-move query runs natively. Generic — any Python
    // (agent-authored) widget tree registers here.
    struct HitRec {
        id: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        z: i32,
    }
    static mut HITTEST: alloc::vec::Vec<HitRec> = alloc::vec::Vec::new();

    /// Clear the hit-test registry (start of a rebuild).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hittest_begin() {
        (*core::ptr::addr_of_mut!(HITTEST)).clear();
    }

    /// Register a hoverable widget rect with its stacking depth `z`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hittest_add(
        id: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        z: i32,
    ) {
        (*core::ptr::addr_of_mut!(HITTEST)).push(HitRec { id, x, y, w, h, z });
    }

    /// Topmost registered widget id containing (mx,my): highest z wins, ties
    /// broken by registration order (later = on top). Returns -1 if none.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hittest_query(mx: i32, my: i32) -> i32 {
        let recs = &*core::ptr::addr_of!(HITTEST);
        let mut best: i32 = -1;
        let mut best_z: i32 = i32::MIN;
        for r in recs.iter() {
            if mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h && r.z >= best_z {
                best_z = r.z;
                best = r.id as i32;
            }
        }
        best
    }

    // ── Per-widget bitmap cache (Rust owns frame compositing) ─────────────
    // Rust composites the scene from cached widget bitmaps every frame; a
    // Python widget re-renders its pixels only when its content changes.
    // A full redraw thus blits unchanged widgets (fast, any widget type)
    // instead of re-running their bytecode draw() — O(changed widgets).
    struct WCache {
        id: u32,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        data: alloc::vec::Vec<u32>,
    }
    static mut WIDGET_CACHE: alloc::vec::Vec<WCache> = alloc::vec::Vec::new();

    unsafe fn wcache_find(id: u32) -> Option<usize> {
        (*core::ptr::addr_of!(WIDGET_CACHE))
            .iter()
            .position(|e| e.id == id)
    }

    /// RGA2-accelerated 32bpp rect copy for the GUI cache/scene paths.
    /// `src_ptr` addresses the TOP-LEFT of the source rect (strides in
    /// PIXELS); the dst window lands at (dst_x,dst_y). Identity mapping makes
    /// virtual == physical for both the kernel heap (cache Vecs, < 4 GiB) and
    /// the static pixel buffer; the driver handles cache clean/invalidate.
    /// Returns false when the engine is absent/busy or the rect is below the
    /// offload threshold — the caller keeps its CPU row-copy fallback.
    #[cfg(feature = "rga-2d")]
    fn rga_copy_rect(
        src_ptr: *const u32,
        src_stride_px: usize,
        dst_ptr: *const u32,
        dst_stride_px: usize,
        dst_x: usize,
        dst_y: usize,
        w: usize,
        h: usize,
    ) -> bool {
        if !crate::drivers::rga_rk3588::should_offload(w as u32, h as u32) {
            return false;
        }
        crate::drivers::rga_rk3588::blit(
            src_ptr as usize,
            src_stride_px * 4,
            w as u32,
            h as u32,
            dst_ptr as usize,
            dst_stride_px * 4,
            dst_x as u32,
            dst_y as u32,
            w as u32,
            h as u32,
        )
    }
    #[cfg(not(feature = "rga-2d"))]
    fn rga_copy_rect(
        _src_ptr: *const u32,
        _src_stride_px: usize,
        _dst_ptr: *const u32,
        _dst_stride_px: usize,
        _dst_x: usize,
        _dst_y: usize,
        _w: usize,
        _h: usize,
    ) -> bool {
        false
    }

    /// Like `rga_copy_rect` but the SOURCE is already coherent in DRAM (the
    /// widget-cache bitmap was flushed once at capture). Skips the per-blit
    /// source cache-clean — the widget-cache blit path uses this.
    #[cfg(feature = "rga-2d")]
    fn rga_copy_rect_src_synced(
        src_ptr: *const u32,
        src_stride_px: usize,
        dst_ptr: *const u32,
        dst_stride_px: usize,
        dst_x: usize,
        dst_y: usize,
        w: usize,
        h: usize,
    ) -> bool {
        if !crate::drivers::rga_rk3588::should_offload(w as u32, h as u32) {
            return false;
        }
        crate::drivers::rga_rk3588::blit_src_presynced(
            src_ptr as usize,
            src_stride_px * 4,
            w as u32,
            h as u32,
            dst_ptr as usize,
            dst_stride_px * 4,
            dst_x as u32,
            dst_y as u32,
            w as u32,
            h as u32,
        )
    }
    #[cfg(not(feature = "rga-2d"))]
    fn rga_copy_rect_src_synced(
        _src_ptr: *const u32,
        _src_stride_px: usize,
        _dst_ptr: *const u32,
        _dst_stride_px: usize,
        _dst_x: usize,
        _dst_y: usize,
        _w: usize,
        _h: usize,
    ) -> bool {
        false
    }

    /// Capture the pixel-buffer rect (x,y,w,h) into widget `id`'s cache — call
    /// right after the widget drew itself. Clamps to screen.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_widget_cache_capture(
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) {
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        if w == 0 || h == 0 {
            return;
        }
        // Reuse the existing entry's buffer when geometry is unchanged: the
        // fresh `vec![0; cw*ch]` per capture was a multi-MB alloc + memset +
        // free on every content change of a large container (both copy paths
        // below fully overwrite the buffer, so old contents don't matter).
        let cache = &mut *core::ptr::addr_of_mut!(WIDGET_CACHE);
        let reuse = wcache_find(id).map(|i| core::mem::take(&mut cache[i].data));
        // Read the rect out of the software pixel buffer.
        let ok = crate::drivers::vga::with_pixels_mut(move |px, stride, mode_w, mode_h| {
            let x1 = (x + w).min(mode_w);
            let y1 = (y + h).min(mode_h);
            if x1 <= x || y1 <= y {
                return None;
            }
            let cw = x1 - x;
            let ch = y1 - y;
            let mut data = match reuse {
                Some(v) if v.len() == cw * ch => v,
                _ => alloc::vec![0u32; cw * ch],
            };
            // RGA2 fast path: engine copy screen-rect -> cache Vec (driver
            // invalidates the dst so the CPU reads fresh DRAM afterwards).
            if !rga_copy_rect(
                px.as_ptr().add(y * stride + x),
                stride,
                data.as_ptr(),
                cw,
                0,
                0,
                cw,
                ch,
            ) {
                for row in 0..ch {
                    let s = (y + row) * stride + x;
                    data[row * cw..row * cw + cw].copy_from_slice(&px[s..s + cw]);
                }
            }
            Some((cw, ch, data))
        });
        let Some((cw, ch, data)) = ok else {
            // The entry's buffer was taken but the capture bailed: mark the
            // entry stale (w=0 never matches a blit rect) so a later blit
            // can't index the now-empty data.
            if let Some(i) = wcache_find(id) {
                cache[i].w = 0;
                cache[i].h = 0;
            }
            return;
        };
        // Source coherency for the blit fast path: clean the freshly captured
        // bitmap to DRAM ONCE here so widget_cache_blit can use the
        // source-presynced RGA path (no per-blit source flush). The CPU-copy
        // capture dirtied these lines; the RGA-copy path already left DRAM
        // current (a second clean is harmless). Kernel-heap Vec: virt == phys.
        #[cfg(feature = "rga-2d")]
        {
            let base = data.as_ptr() as usize;
            let bytes = data.len() * 4;
            if bytes != 0 {
                crate::arch::aarch64::flush_data_cache_range(base, base + bytes);
            }
        }
        if let Some(i) = wcache_find(id) {
            let e = &mut cache[i];
            e.x = x;
            e.y = y;
            e.w = cw;
            e.h = ch;
            e.data = data;
        } else {
            cache.push(WCache {
                id,
                x,
                y,
                w: cw,
                h: ch,
                data,
            });
        }
    }

    /// Patch widget `id`'s cached composite in place from the CURRENT pixel
    /// buffer, over the damage rect (dx,dy,dw,dh) in screen coordinates.
    ///
    /// Succeeds (returns 1) only when the cache entry exists at exactly the
    /// caller-supplied widget rect (wx,wy,ww,wh) — i.e. the composite matches
    /// the widget's current geometry. This lets a partial redraw heal an
    /// ANCESTOR container's composite after repainting a leaf child, so the
    /// next full redraw blits the container in one native call instead of
    /// re-rendering it interpreted (the 200-360 ms TabView term).
    /// An empty intersection still returns 1: the geometry is valid and
    /// there is simply nothing to patch.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_widget_cache_update_rect(
        id: u32,
        wx: u32,
        wy: u32,
        ww: u32,
        wh: u32,
        dx: u32,
        dy: u32,
        dw: u32,
        dh: u32,
    ) -> i32 {
        let (wx, wy, ww, wh) = (wx as usize, wy as usize, ww as usize, wh as usize);
        let (dx, dy, dw, dh) = (dx as usize, dy as usize, dw as usize, dh as usize);
        if ww == 0 || wh == 0 {
            return 0;
        }
        let cache = &mut *core::ptr::addr_of_mut!(WIDGET_CACHE);
        let Some(i) = wcache_find(id) else { return 0 };
        let e = &mut cache[i];
        if e.x != wx || e.y != wy || e.w != ww || e.h != wh || e.data.len() != ww * wh {
            return 0; // composite is stale/absent at this geometry
        }
        // Intersect the damage rect with the widget rect.
        let x0 = dx.max(wx);
        let y0 = dy.max(wy);
        let x1 = (dx + dw).min(wx + ww);
        let y1 = (dy + dh).min(wy + wh);
        if x1 <= x0 || y1 <= y0 {
            return 1; // valid geometry, nothing to patch
        }
        let dst_ptr = e.data.as_mut_ptr();
        let patched = crate::drivers::vga::with_pixels_mut(|px, stride, mode_w, mode_h| {
            let cx1 = x1.min(mode_w);
            let cy1 = y1.min(mode_h);
            if cx1 <= x0 || cy1 <= y0 {
                return true; // off-screen damage — nothing to do
            }
            let span = cx1 - x0;
            let copy_h = cy1 - y0;
            if rga_copy_rect(
                px.as_ptr().add(y0 * stride + x0),
                stride,
                dst_ptr,
                ww,
                x0 - wx,
                y0 - wy,
                span,
                copy_h,
            ) {
                return true;
            }
            let dst = core::slice::from_raw_parts_mut(dst_ptr, ww * wh);
            for row in y0..cy1 {
                let s = row * stride + x0;
                let d = (row - wy) * ww + (x0 - wx);
                dst[d..d + span].copy_from_slice(&px[s..s + span]);
            }
            true
        });
        // Keep the cached bitmap coherent in DRAM for the source-presynced blit
        // path: a CPU-path patch above dirtied these rows of `data` without
        // flushing (the RGA path already invalidated them). Clean the patched
        // rows' bounding range. Over-covering full rows / the RGA case is
        // harmless. Without this, a later widget_cache_blit could read stale
        // DRAM for a just-healed composite. Kernel-heap Vec: virt == phys.
        #[cfg(feature = "rga-2d")]
        if patched && y1 > y0 {
            let base = e.data.as_ptr() as usize;
            let start = base + (y0 - wy) * ww * 4;
            let end = base + (y1 - wy) * ww * 4;
            crate::arch::aarch64::flush_data_cache_range(start, end);
        }
        if patched {
            1
        } else {
            0
        }
    }

    /// Blit widget `id`'s cached bitmap into the pixel buffer, but only if the
    /// cache exists at the SAME rect (x,y,w,h). Returns 1 on blit, 0 if the
    /// cache is missing/stale (caller must redraw the widget). Marks dirty.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_widget_cache_blit(
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> i32 {
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        let Some(i) = wcache_find(id) else { return 0 };
        let cache = &*core::ptr::addr_of!(WIDGET_CACHE);
        let e = &cache[i];
        if e.x != x || e.y != y || e.w != w || e.h != h {
            return 0; // geometry changed — stale
        }
        let src = e.data.as_ptr();
        let cw = e.w;
        let ch = e.h;
        let done = crate::drivers::vga::with_pixels_mut(|px, stride, mode_w, mode_h| {
            let x1 = (x + cw).min(mode_w);
            let y1 = (y + ch).min(mode_h);
            if x1 <= x || y1 <= y {
                return false;
            }
            let span = x1 - x;
            // Source (cached bitmap) was cleaned to DRAM at capture — skip the
            // redundant per-blit source flush.
            if rga_copy_rect_src_synced(src, cw, px.as_ptr(), stride, x, y, span, y1 - y) {
                return true;
            }
            let src = core::slice::from_raw_parts(src, cw * ch);
            for row in 0..(y1 - y) {
                let s = row * cw;
                let d = (y + row) * stride + x;
                px[d..d + span].copy_from_slice(&src[s..s + span]);
            }
            true
        });
        if !done {
            return 0;
        }
        crate::drivers::vga::mark_dirty_rect(y, ch);
        1
    }

    /// Hover fast path: repaint the sub-rect (sx,sy,sw,sh — absolute screen
    /// coords) of widget `id`'s cached bitmap, optionally alpha-blending
    /// `tint` (ARGB; alpha 0 = plain restore) over it, and flush just that
    /// rect to the display. Lets a hover enter/leave repaint a leaf widget
    /// from its container's cached composite without running any Python
    /// draw() — the interpreted redraw was the per-crossing hover cost.
    /// Returns 1 on success, 0 when the cache is missing or the sub-rect
    /// falls outside it (caller falls back to the partial-redraw path).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_widget_cache_hover(
        id: u32,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        tint: u32,
    ) -> i32 {
        if sw <= 0 || sh <= 0 || sx < 0 || sy < 0 {
            return 0;
        }
        let (sx, sy, sw, sh) = (sx as usize, sy as usize, sw as usize, sh as usize);
        let Some(i) = wcache_find(id) else { return 0 };
        let cache = &*core::ptr::addr_of!(WIDGET_CACHE);
        let e = &cache[i];
        // Sub-rect must lie fully inside the cached composite.
        if sx < e.x || sy < e.y || sx + sw > e.x + e.w || sy + sh > e.y + e.h {
            return 0;
        }
        let src = e.data.as_ptr();
        let (cw, ch) = (e.w, e.h);
        let (ex, ey) = (e.x, e.y);
        let ta = (tint >> 24) & 0xFF;
        let (tr, tg, tb) = ((tint >> 16) & 0xFF, (tint >> 8) & 0xFF, tint & 0xFF);
        let done = crate::drivers::vga::with_pixels_mut(|px, stride, mode_w, mode_h| {
            let x1 = (sx + sw).min(mode_w);
            let y1 = (sy + sh).min(mode_h);
            if x1 <= sx || y1 <= sy {
                return false;
            }
            let span = x1 - sx;
            if ta == 0
                && rga_copy_rect_src_synced(
                    src.add((sy - ey) * cw + (sx - ex)),
                    cw,
                    px.as_ptr(),
                    stride,
                    sx,
                    sy,
                    span,
                    y1 - sy,
                )
            {
                return true;
            }
            let src = core::slice::from_raw_parts(src, cw * ch);
            for row in 0..(y1 - sy) {
                let s = (sy + row - ey) * cw + (sx - ex);
                let d = (sy + row) * stride + sx;
                if ta == 0 {
                    px[d..d + span].copy_from_slice(&src[s..s + span]);
                } else {
                    for col in 0..span {
                        let c = src[s + col];
                        let (r, g, b) = ((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF);
                        let br = (r * (255 - ta) + tr * ta) / 255;
                        let bg = (g * (255 - ta) + tg * ta) / 255;
                        let bb = (b * (255 - ta) + tb * ta) / 255;
                        px[d + col] = 0xFF00_0000 | (br << 16) | (bg << 8) | bb;
                    }
                }
            }
            true
        });
        if !done {
            return 0;
        }
        crate::drivers::vga::flush_rects(&[(sx, sy, sw, sh)]);
        1
    }

    /// Drop all cached widget bitmaps (e.g. on theme change / resolution
    /// change / to reclaim memory).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_widget_cache_clear() {
        (*core::ptr::addr_of_mut!(WIDGET_CACHE)).clear();
    }

    // ── Native widget renderers (Rust "complete draw") ────────────────────
    // Porting a widget's whole draw() into one native call collapses the
    // MicroPython per-primitive interpreter cost (arg eval: gui.sc()/
    // ui_scale()/theme dict lookups per line) that makes a Python card
    // ~10-50 ms. A shared theme-color store (set once on theme apply) keeps
    // the per-card FFI arg lists small.
    static mut GUI_THEME: [u32; 32] = [0; 32];

    /// Set theme colour slot `idx` (see the THEME_* indices mirrored in
    /// gui.py). Called on theme apply; cheap.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_theme_set(idx: u32, color: u32) {
        let i = idx as usize;
        if i < 32 {
            (*core::ptr::addr_of_mut!(GUI_THEME))[i] = color;
        }
    }

    /// Read theme colour slot `idx` (0 past the table).  For a native caller
    /// that lends the store its own colours for one draw and puts the
    /// previous ones back (`ui_engine`, 2026-11-28).
    pub(crate) unsafe fn gui_theme_get(idx: u32) -> u32 {
        (*core::ptr::addr_of!(GUI_THEME))
            .get(idx as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Native MetricCard renderer — 1:1 port of MetricCard.draw + _card_surface
    /// in gui_illustration.py. Theme colours come from GUI_THEME; per-card
    /// values (rect, scale, desktop flag, active, progress, accent, the three
    /// label strings) are passed in.
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_metric_card(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        scale: u32,
        desktop: u32,
        active: u32,
        progress: u32,
        accent: u32,
        title_ptr: *const u8,
        title_len: u32,
        value_ptr: *const u8,
        value_len: u32,
        sub_ptr: *const u8,
        sub_len: u32,
    ) {
        use crate::drivers::vga;
        let s = scale.max(1) as usize;
        let sc = |n: usize| n * s;
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        let theme = &*core::ptr::addr_of!(GUI_THEME);
        let bg = theme[0];
        let border_c = theme[1];
        let text_sec = theme[2];
        let title_txt_active = theme[3];
        let text = theme[4];
        let separator = theme[5];
        let text_tert = theme[6];
        let active = active != 0;
        let border = if active { accent } else { border_c };
        let radius = sc(10);
        // _ui_px(base, hi) = sc(hi) when ui_scale>1 else sc(base).
        let uipx = |base: usize, hi: usize| -> usize {
            if s > 1 {
                sc(hi)
            } else {
                sc(base)
            }
        };
        let (soff, slay) = if desktop != 0 {
            (uipx(9, 3), uipx(6, 2))
        } else {
            (uipx(7, 2), uipx(5, 2))
        };
        // _card_surface
        vga::draw_shadow(x, y, w, h, soff, slay);
        vga::fill_rounded_rect(x, y, w, h, radius, bg);
        vga::draw_hline(x, y, w, border);
        vga::draw_hline(x, y + h.saturating_sub(1), w, border);
        vga::draw_vline(x, y, h, border);
        vga::draw_vline(x + w.saturating_sub(1), y, h, border);
        if active {
            vga::fill_rect(
                x + sc(12),
                y + sc(8),
                w.saturating_sub(sc(24)),
                sc(2),
                accent,
            );
        }
        let as_str = |p: *const u8, l: u32| -> &str {
            if p.is_null() || l == 0 {
                ""
            } else {
                core::str::from_utf8(slice::from_raw_parts(p, l as usize)).unwrap_or("")
            }
        };
        let title = as_str(title_ptr, title_len);
        let value = as_str(value_ptr, value_len);
        let subtitle = as_str(sub_ptr, sub_len);
        crate::kernel::font::draw_str_scaled(x + sc(10), y + sc(10), title, text_sec, None, s);
        let val_col = if active { title_txt_active } else { text };
        crate::kernel::font::draw_str_scaled(x + sc(10), y + sc(30), value, val_col, None, s);
        // pulse dot
        let dot = sc(10);
        vga::fill_rounded_rect(
            x + w.saturating_sub(sc(24)),
            y + sc(12),
            dot,
            dot,
            dot / 2,
            accent,
        );
        // progress bar track + fill
        let bar_y = y + h.saturating_sub(sc(34));
        let bar_w = w.saturating_sub(sc(20));
        let bar_h = sc(8);
        vga::fill_rounded_rect(x + sc(10), bar_y, bar_w, bar_h, bar_h / 2, separator);
        let fill_w = bar_w * (progress.min(100) as usize) / 100;
        if fill_w > 0 {
            vga::fill_rounded_rect(x + sc(10), bar_y, fill_w, bar_h, bar_h / 2, accent);
        }
        crate::kernel::font::draw_str_scaled(
            x + sc(10),
            y + h.saturating_sub(sc(20)),
            subtitle,
            text_tert,
            None,
            s,
        );
    }

    /// Lerp two opaque ARGB colours: t=0→c1, t=256→c2 (matches gui.color_blend).
    #[inline]
    fn color_blend(c1: u32, c2: u32, t: i32) -> u32 {
        let t = t.clamp(0, 256) as u32;
        let t2 = 256 - t;
        let ch = |sh: u32| -> u32 { (((c1 >> sh) & 0xFF) * t2 + ((c2 >> sh) & 0xFF) * t) >> 8 };
        0xFF00_0000 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
    }

    /// Shared `_card_surface` (shadow + rounded bg + border + optional active
    /// top-bar). `s` = ui scale, `desktop` = _showcase_desktop_mode flag.
    #[allow(clippy::too_many_arguments)]
    unsafe fn card_surface(
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        s: usize,
        desktop: bool,
        accent: u32,
        active: bool,
    ) {
        use crate::drivers::vga;
        let sc = |n: usize| n * s;
        let theme = &*core::ptr::addr_of!(GUI_THEME);
        let bg = theme[0];
        let border_c = theme[1];
        let border = if active { accent } else { border_c };
        let radius = sc(10);
        let uipx = |base: usize, hi: usize| -> usize {
            if s > 1 {
                sc(hi)
            } else {
                sc(base)
            }
        };
        let (soff, slay) = if desktop {
            (uipx(9, 3), uipx(6, 2))
        } else {
            (uipx(7, 2), uipx(5, 2))
        };
        vga::draw_shadow(x, y, w, h, soff, slay);
        vga::fill_rounded_rect(x, y, w, h, radius, bg);
        vga::draw_hline(x, y, w, border);
        vga::draw_hline(x, y + h.saturating_sub(1), w, border);
        vga::draw_vline(x, y, h, border);
        vga::draw_vline(x + w.saturating_sub(1), y, h, border);
        if active {
            vga::fill_rect(
                x + sc(12),
                y + sc(8),
                w.saturating_sub(sc(24)),
                sc(2),
                accent,
            );
        }
    }

    unsafe fn ffi_str<'a>(p: *const u8, l: u32) -> &'a str {
        if p.is_null() || l == 0 {
            ""
        } else {
            core::str::from_utf8(slice::from_raw_parts(p, l as usize)).unwrap_or("")
        }
    }

    /// RowsCard frame: surface (always active) + title + right-aligned badge +
    /// footer pill. Rows are drawn separately by nexusai_gui_rows_card_row.
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_rows_card_frame(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        scale: u32,
        desktop: u32,
        accent: u32,
        title_ptr: *const u8,
        title_len: u32,
        badge_ptr: *const u8,
        badge_len: u32,
        footer_ptr: *const u8,
        footer_len: u32,
    ) {
        use crate::drivers::vga;
        let s = scale.max(1) as usize;
        let sc = |n: usize| n * s;
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        let theme = &*core::ptr::addr_of!(GUI_THEME);
        let text = theme[4];
        let text_tert = theme[6];
        let text_sec = theme[2];
        let client_bg = theme[7];
        card_surface(x, y, w, h, s, desktop != 0, accent, true);
        let title = ffi_str(title_ptr, title_len);
        let badge = ffi_str(badge_ptr, badge_len);
        let footer = ffi_str(footer_ptr, footer_len);
        crate::kernel::font::draw_str_scaled(x + sc(10), y + sc(10), title, text, None, s);
        let bw = crate::kernel::font::str_width(badge, s);
        crate::kernel::font::draw_str_scaled(
            x + w.saturating_sub(bw + sc(10)),
            y + sc(10),
            badge,
            text_tert,
            None,
            s,
        );
        // footer pill
        let footer_y = y + h.saturating_sub(sc(36));
        let pill_h = sc(18);
        vga::fill_rounded_rect(
            x + sc(10),
            footer_y,
            w.saturating_sub(sc(20)),
            pill_h,
            pill_h / 2,
            client_bg,
        );
        crate::kernel::font::draw_str_scaled(
            x + sc(18),
            footer_y + sc(2),
            footer,
            text_sec,
            None,
            s,
        );
    }

    /// One RowsCard row `i` of `n`; `color` is the pre-resolved tone colour.
    /// Layout mirrors RowsCard.draw (row_h=sc(26), body_y=y+sc(34)).
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_rows_card_row(
        x: u32,
        y: u32,
        w: u32,
        scale: u32,
        accent: u32,
        active_row: u32,
        i: u32,
        n: u32,
        color: u32,
        label_ptr: *const u8,
        label_len: u32,
        status_ptr: *const u8,
        status_len: u32,
    ) {
        use crate::drivers::vga;
        let s = scale.max(1) as usize;
        let sc = |m: usize| m * s;
        let (x, y, w) = (x as usize, y as usize, w as usize);
        let i = i as usize;
        let n = n.max(1) as usize;
        let theme = &*core::ptr::addr_of!(GUI_THEME);
        let client_bg = theme[7];
        let title_txt_active = theme[3];
        let text = theme[4];
        let row_h = sc(26);
        let body_y = y + sc(34);
        let ry = body_y + i * row_h;
        let rh = sc(22);
        let active = i == (active_row as usize % n);
        let bg = if active {
            color_blend(client_bg, accent, 72)
        } else {
            client_bg
        };
        vga::fill_rounded_rect(x + sc(8), ry, w.saturating_sub(sc(16)), rh, sc(6), bg);
        if active {
            vga::draw_hline(x + sc(8), ry, w.saturating_sub(sc(16)), accent);
            vga::draw_hline(
                x + sc(8),
                ry + rh.saturating_sub(1),
                w.saturating_sub(sc(16)),
                accent,
            );
            vga::draw_vline(x + sc(8), ry, rh, accent);
            vga::draw_vline(x + w.saturating_sub(sc(8) + 1), ry, rh, accent);
        }
        let dot = sc(8);
        vga::fill_rounded_rect(x + sc(16), ry + sc(7), dot, dot, sc(4), color);
        let label = ffi_str(label_ptr, label_len);
        let status = ffi_str(status_ptr, status_len);
        let fg = if active { title_txt_active } else { text };
        crate::kernel::font::draw_str_scaled(x + sc(32), ry + sc(3), label, fg, None, s);
        let sfg = if active { accent } else { color };
        let stw = crate::kernel::font::str_width(status, s);
        crate::kernel::font::draw_str_scaled(
            x + w.saturating_sub(stw + sc(14)),
            ry + sc(3),
            status,
            sfg,
            None,
            s,
        );
    }

    /// LogCard frame: surface (always active) + title + right-aligned badge.
    /// Lines drawn by nexusai_gui_log_card_line. (No footer pill.)
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_log_card_frame(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        scale: u32,
        desktop: u32,
        accent: u32,
        title_ptr: *const u8,
        title_len: u32,
        badge_ptr: *const u8,
        badge_len: u32,
    ) {
        let s = scale.max(1) as usize;
        let sc = |n: usize| n * s;
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        let theme = &*core::ptr::addr_of!(GUI_THEME);
        let text = theme[4];
        let text_tert = theme[6];
        card_surface(x, y, w, h, s, desktop != 0, accent, true);
        let title = ffi_str(title_ptr, title_len);
        let badge = ffi_str(badge_ptr, badge_len);
        crate::kernel::font::draw_str_scaled(x + sc(10), y + sc(10), title, text, None, s);
        let bw = crate::kernel::font::str_width(badge, s);
        crate::kernel::font::draw_str_scaled(
            x + w.saturating_sub(bw + sc(10)),
            y + sc(10),
            badge,
            text_tert,
            None,
            s,
        );
    }

    /// One LogCard line `i` of `n`; `color` is the pre-resolved tone colour.
    /// Layout mirrors LogCard.draw (line_h=sc(21), body_y=y+sc(30)).
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_log_card_line(
        x: u32,
        y: u32,
        w: u32,
        scale: u32,
        accent: u32,
        active_row: u32,
        i: u32,
        n: u32,
        color: u32,
        text_ptr: *const u8,
        text_len: u32,
    ) {
        use crate::drivers::vga;
        let s = scale.max(1) as usize;
        let sc = |m: usize| m * s;
        let (x, y, w) = (x as usize, y as usize, w as usize);
        let i = i as usize;
        let n = n.max(1) as usize;
        let theme = &*core::ptr::addr_of!(GUI_THEME);
        let client_bg = theme[7];
        let title_txt_active = theme[3];
        let line_h = sc(16) + sc(5);
        let body_y = y + sc(30);
        let ly = body_y + i * line_h;
        let active = i == (active_row as usize % n);
        if active {
            let top = ly.saturating_sub(sc(2));
            vga::fill_rounded_rect(
                x + sc(8),
                top,
                w.saturating_sub(sc(16)),
                line_h,
                sc(6),
                color_blend(client_bg, accent, 68),
            );
            vga::draw_hline(x + sc(8), top, w.saturating_sub(sc(16)), accent);
            vga::draw_hline(
                x + sc(8),
                top + line_h.saturating_sub(1),
                w.saturating_sub(sc(16)),
                accent,
            );
            vga::draw_vline(x + sc(8), top, line_h, accent);
            vga::draw_vline(x + w.saturating_sub(sc(8) + 1), top, line_h, accent);
        }
        let fg = if active { title_txt_active } else { color };
        let text = ffi_str(text_ptr, text_len);
        crate::kernel::font::draw_str_scaled(x + sc(12), ly, text, fg, None, s);
    }

    // ── Native framework-widget renderers ────────────────────────────────
    // Generic controls (Button/CheckBox/RadioButton/ProgressBar) that any
    // agent-authored Python GUI uses. State-based colours resolve here from
    // GUI_THEME (framework slots 8..17) so the whole draw is one native call.
    // Framework theme slots (mirror gui.py THEME_FW_*):
    //   8=accent 9=border 10=border_active 11=input_bg 12=disabled_bg
    //   13=disabled 14=text 15=white 16=sep 17=text_inv
    #[inline]
    unsafe fn th(i: usize) -> u32 {
        (*core::ptr::addr_of!(GUI_THEME))[i]
    }

    /// Native Button. flags: bit0 enabled, bit1 pressed, bit2 hovered,
    /// bit3 focused. base_bg/base_fg are the button's own colours.
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_button2(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        uiscale: u32,
        textscale: u32,
        flags: u32,
        base_bg: u32,
        base_fg: u32,
        label_ptr: *const u8,
        label_len: u32,
    ) {
        use crate::drivers::vga;
        let s = uiscale.max(1) as usize;
        let ts = textscale.max(1) as usize;
        let sc = |n: usize| n * s;
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        let enabled = flags & 1 != 0;
        let pressed = flags & 2 != 0;
        let hovered = flags & 4 != 0;
        let focused = flags & 8 != 0;
        let window_bg = th(0);
        let accent = th(8);
        let border0 = th(9);
        let border_active = th(10);
        let dis_bg = th(12);
        let dis_fg = th(13);
        let (bg, fg) = if !enabled {
            (dis_bg, dis_fg)
        } else if pressed {
            (color_blend(base_bg, window_bg, 40), base_fg)
        } else if hovered {
            (color_blend(base_bg, window_bg, 18), base_fg)
        } else {
            (base_bg, base_fg)
        };
        let radius = (h / 2).min(sc(12));
        let mut border = color_blend(border0, bg, if enabled { 182 } else { 132 });
        if focused {
            border = color_blend(border, border_active, 72);
        } else if hovered && !pressed {
            border = color_blend(border, accent, 18);
        }
        vga::fill_rounded_rect(x, y, w, h, radius, border);
        if w > 2 && h > 2 {
            vga::fill_rounded_rect(
                x + 1,
                y + 1,
                w - 2,
                h - 2,
                (radius.saturating_sub(1)).max(1),
                bg,
            );
        }
        let label = ffi_str(label_ptr, label_len);
        if !label.is_empty() {
            let lw = label.chars().count() * 8 * ts;
            let lx = x + w.saturating_sub(lw) / 2;
            let ly = y + h.saturating_sub(16 * ts) / 2;
            crate::kernel::font::draw_str_scaled(lx, ly, label, fg, None, ts);
        }
    }

    /// Native ProgressBar (determinate). flags: bit0 enabled, bit1 show_text.
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_progress(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        uiscale: u32,
        flags: u32,
        value: u32,
        base_bg: u32,
        base_fg: u32,
    ) {
        use crate::drivers::vga;
        let s = uiscale.max(1) as usize;
        let sc = |n: usize| n * s;
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        let enabled = flags & 1 != 0;
        let show_text = flags & 2 != 0;
        let window_bg = th(0);
        let dis_bg = th(12);
        let dis_fg = th(13);
        let white = th(15);
        let text = th(14);
        let bg = if enabled { base_bg } else { dis_bg };
        let radius = (h / 2).min(sc(8));
        let border = color_blend(th(9), bg, if enabled { 184 } else { 148 });
        vga::fill_rounded_rect(x, y, w, h, radius, border);
        if w > 2 && h > 2 {
            let track = color_blend(bg, window_bg, if enabled { 28 } else { 18 });
            vga::fill_rounded_rect(
                x + 1,
                y + 1,
                w - 2,
                h - 2,
                (radius.saturating_sub(1)).max(1),
                track,
            );
        }
        let fg = if enabled { base_fg } else { dis_fg };
        let inner_w = w.saturating_sub(sc(4));
        let v = value.min(100) as usize;
        let fill_w = inner_w * v / 100;
        if fill_w > 0 {
            vga::fill_rounded_rect(
                x + sc(2),
                y + sc(2),
                fill_w,
                h.saturating_sub(sc(4)),
                (radius.saturating_sub(2)).max(1),
                fg,
            );
        }
        if show_text {
            // '%d%%' centered; colour flips over the fill.
            let mut buf = [0u8; 5];
            let mut n = 0usize;
            let digits = if v >= 100 {
                &b"100"[..]
            } else if v >= 10 {
                buf[0] = b'0' + (v / 10) as u8;
                buf[1] = b'0' + (v % 10) as u8;
                &buf[..2]
            } else {
                buf[0] = b'0' + v as u8;
                &buf[..1]
            };
            let mut lbl = [0u8; 8];
            for &d in digits {
                lbl[n] = d;
                n += 1;
            }
            lbl[n] = b'%';
            n += 1;
            let label = core::str::from_utf8(&lbl[..n]).unwrap_or("");
            let lw = n * 8 * s;
            let tx = x + w.saturating_sub(lw) / 2;
            let ty = y + h.saturating_sub(16 * s) / 2;
            let col = if tx < x + 2 + fill_w { white } else { text };
            crate::kernel::font::draw_str_scaled(tx, ty, label, col, None, s);
        }
    }

    /// Native CheckBox (bit0 enabled, bit1 checked, bit2 hovered) or
    /// RadioButton (bit3 = radio: round dot instead of tick).
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_check(
        x: u32,
        y: u32,
        h: u32,
        box_sz: u32,
        uiscale: u32,
        textscale: u32,
        flags: u32,
        label_ptr: *const u8,
        label_len: u32,
    ) {
        use crate::drivers::vga;
        let s = uiscale.max(1) as usize;
        let ts = textscale.max(1) as usize;
        let sc = |n: usize| n * s;
        let (x, y, h) = (x as usize, y as usize, h as usize);
        let box_ = box_sz as usize;
        let enabled = flags & 1 != 0;
        let checked = flags & 2 != 0;
        let hovered = flags & 4 != 0;
        let radio = flags & 8 != 0;
        let accent = th(8);
        let window_bg = th(0);
        let border0 = th(9);
        let input_bg = th(11);
        let dis_bg = th(12);
        let dis = th(13);
        let white = th(15);
        let text = th(14);
        let bx = x + sc(2);
        let by = y + (h.saturating_sub(box_)) / 2;
        let radius = if radio {
            box_ / 2
        } else {
            (box_ / 5).max(sc(2))
        };
        let (fill_bg, border_c) = if checked && enabled {
            (
                color_blend(accent, window_bg, 22),
                color_blend(border0, accent, 178),
            )
        } else if !enabled {
            (dis_bg, color_blend(border0, dis_bg, 78))
        } else if hovered {
            (
                color_blend(input_bg, accent, 24),
                color_blend(border0, accent, 88),
            )
        } else {
            (
                color_blend(input_bg, window_bg, 24),
                color_blend(border0, fill_bg_default(input_bg, window_bg), 172),
            )
        };
        vga::fill_rounded_rect(bx, by, box_, box_, radius, border_c);
        if box_ > 2 {
            vga::fill_rounded_rect(
                bx + 1,
                by + 1,
                box_ - 2,
                box_ - 2,
                (radius.saturating_sub(1)).max(1),
                fill_bg,
            );
        }
        if checked {
            let ink = if !enabled { dis } else { white };
            if radio {
                let inner = (box_.saturating_sub(sc(12))).max(sc(4));
                let off = (box_ - inner) / 2;
                vga::fill_rounded_rect(bx + off, by + off, inner, inner, inner / 2, ink);
            } else {
                let thk = sc(2).max(2);
                let arm1 = (box_ / 4).max(1);
                let arm2 = (box_ / 2).max(1);
                let cx0 = bx + box_ / 5;
                let cy0 = by + box_ / 2;
                for i in 0..arm1 {
                    vga::fill_rect(cx0 + i, cy0 + i, thk, thk, ink);
                }
                for i in 0..arm2 {
                    vga::fill_rect(
                        cx0 + arm1 + i,
                        (cy0 + arm1).saturating_sub(1 + i),
                        thk,
                        thk,
                        ink,
                    );
                }
            }
        }
        let lbl_col = if !enabled { dis } else { text };
        let label = ffi_str(label_ptr, label_len);
        let label_x = x + box_ + sc(8);
        let char_h = 16 * ts;
        // Ambient face (font library, 2026-11-28): the NXUI engine's
        // font for this node; builtin for the `gui` toolkit, which reaches
        // this painter with no ambient face.
        crate::kernel::font::draw_ambient(
            label_x,
            y + (h.saturating_sub(char_h)) / 2,
            label,
            lbl_col,
            None,
            ts,
        );
    }

    #[inline]
    fn fill_bg_default(input_bg: u32, window_bg: u32) -> u32 {
        color_blend(input_bg, window_bg, 24)
    }

    // ── Scene bitmap cache (retained-mode partial redraws) ────────────────
    // A full Python redraw re-runs ~150 interpreted widget draw() methods
    // (~700 ms). To repaint only a changed widget without that cost, we keep
    // a snapshot of the last full scene and let a partial restore the widget's
    // rect from it (guaranteed-clean background) before redrawing the widget —
    // no per-widget opacity/parent assumptions. Single-threaded GUI: plain
    // statics mirror the module's other cursor-overlay state.
    static mut SCENE_CACHE: Option<alloc::vec::Vec<u32>> = None;
    static mut SCENE_CACHE_W: usize = 0;
    static mut SCENE_CACHE_H: usize = 0;

    /// Snapshot the composed scene (the software pixel buffer) into the cache.
    /// Call right after a full redraw. Allocates/reuses a screen-sized buffer.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scene_snapshot() {
        let status = crate::drivers::vga::status();
        let (w, h) = (status.mode_width, status.mode_height);
        let n = w.saturating_mul(h);
        if n == 0 {
            return;
        }
        let cache = &mut *core::ptr::addr_of_mut!(SCENE_CACHE);
        if cache.as_ref().map(|c| c.len()) != Some(n) {
            *cache = Some(alloc::vec![0u32; n]);
        }
        if let Some(buf) = cache {
            // save_rect reads the software pixel buffer (the composed frame).
            if crate::drivers::vga::save_rect(0, 0, w, h, buf) == n {
                SCENE_CACHE_W = w;
                SCENE_CACHE_H = h;
            } else {
                SCENE_CACHE_W = 0;
                SCENE_CACHE_H = 0;
            }
        }
    }

    /// True if a valid scene cache exists for the current resolution.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scene_cache_valid() -> i32 {
        let status = crate::drivers::vga::status();
        let ok = SCENE_CACHE_W == status.mode_width
            && SCENE_CACHE_H == status.mode_height
            && SCENE_CACHE_W != 0
            && (*core::ptr::addr_of!(SCENE_CACHE)).is_some();
        ok as i32
    }

    /// Restore `[x,y,w,h]` of the software pixel buffer from the scene cache
    /// and mark it dirty. Returns 1 on success, 0 if the cache is invalid /
    /// resolution changed (caller must full-redraw). Clamps to screen.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scene_restore_rect(x: u32, y: u32, w: u32, h: u32) -> i32 {
        let cw = SCENE_CACHE_W;
        let ch = SCENE_CACHE_H;
        if cw == 0 || ch == 0 {
            return 0;
        }
        let buf_ptr = match &*core::ptr::addr_of!(SCENE_CACHE) {
            Some(b) => b.as_ptr(),
            None => return 0,
        };
        let x = x as usize;
        let y = y as usize;
        let w = w as usize;
        let h = h as usize;
        let ok = crate::drivers::vga::with_pixels_mut(|px, stride, mode_w, mode_h| {
            if cw != mode_w || ch != mode_h {
                return false;
            }
            let x1 = (x + w).min(mode_w);
            let y1 = (y + h).min(mode_h);
            if x1 <= x || y1 <= y {
                return true; // nothing to do, but cache is valid
            }
            let n = x1 - x;
            // RGA2 fast path: DRAM->DRAM engine copy of the whole rect (the
            // scene cache and pixel buffer are distinct allocations). Falls
            // back to the CPU row loop for small rects / engine busy.
            if rga_copy_rect(
                buf_ptr.add(y * cw + x),
                cw,
                px.as_ptr(),
                stride,
                x,
                y,
                n,
                y1 - y,
            ) {
                return true;
            }
            // SAFETY: SCENE_CACHE is a distinct static from the display buffer;
            // both spans are bounds-checked (cw==mode_w, rows < y1 <= mode_h).
            let src = core::slice::from_raw_parts(buf_ptr, cw * ch);
            for row in y..y1 {
                let s = row * cw + x;
                let d = row * stride + x;
                px[d..d + n].copy_from_slice(&src[s..s + n]);
            }
            true
        });
        if !ok {
            return 0;
        }
        if y < ch {
            crate::drivers::vga::mark_dirty_rect(y, h.min(ch - y));
        }
        1
    }

    /// Copy `[x,y,w,h]` of the CURRENT software pixel buffer INTO the scene
    /// cache — the reverse of restore. Called after a partial repaint so the
    /// snapshot tracks the live screen; without this every partial made the
    /// cache staler, and later restores (especially the focus-ring-inflated
    /// margins) painted STALE RINGS of old pixels around repainted widgets —
    /// the on-board "GUI appearance inconsistency". Returns 1 on success.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scene_update_rect(x: u32, y: u32, w: u32, h: u32) -> i32 {
        let cw = SCENE_CACHE_W;
        let ch = SCENE_CACHE_H;
        if cw == 0 || ch == 0 {
            return 0;
        }
        let buf_ptr = match &mut *core::ptr::addr_of_mut!(SCENE_CACHE) {
            Some(b) => b.as_mut_ptr(),
            None => return 0,
        };
        let x = x as usize;
        let y = y as usize;
        let w = w as usize;
        let h = h as usize;
        let ok = crate::drivers::vga::with_pixels_mut(|px, stride, mode_w, mode_h| {
            if cw != mode_w || ch != mode_h {
                return false;
            }
            let x1 = (x + w).min(mode_w);
            let y1 = (y + h).min(mode_h);
            if x1 <= x || y1 <= y {
                return true;
            }
            let n = x1 - x;
            if rga_copy_rect(
                px.as_ptr().add(y * stride + x),
                stride,
                buf_ptr,
                cw,
                x,
                y,
                n,
                y1 - y,
            ) {
                return true;
            }
            let dst = core::slice::from_raw_parts_mut(buf_ptr, cw * ch);
            for row in y..y1 {
                let s = row * stride + x;
                let d = row * cw + x;
                dst[d..d + n].copy_from_slice(&px[s..s + n]);
            }
            true
        });
        ok as i32
    }

    /// Fill a rectangle with an ARGB colour.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_fill_rect(x: u32, y: u32, w: u32, h: u32, argb: u32) {
        crate::drivers::vga::fill_rect(x as usize, y as usize, w as usize, h as usize, argb);
    }

    /// Clear the entire screen with an ARGB colour.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_clear(argb: u32) {
        crate::drivers::vga::clear(argb);
    }

    /// Draw a text string at (x,y) with foreground colour and optional
    /// background colour (bg=0 means transparent). scale=1 for normal size.
    /// Returns the x position after the last glyph.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_text(
        x: u32,
        y: u32,
        text_ptr: *const u8,
        text_len: u32,
        fg: u32,
        bg: u32,
        scale: u32,
    ) -> u32 {
        const GUI_MAX_TEXT_BYTES: usize = 2048;

        if text_ptr.is_null() || text_len == 0 {
            return x;
        }

        let text_len = text_len as usize;
        if text_len > GUI_MAX_TEXT_BYTES {
            return x;
        }

        let bytes = slice::from_raw_parts(text_ptr, text_len);
        let s = match core::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => return x,
        };
        let bg_opt = if bg == 0 { None } else { Some(bg) };
        let sc = if scale == 0 { 1 } else { scale as usize };
        crate::kernel::font::draw_str_scaled(x as usize, y as usize, s, fg, bg_opt, sc) as u32
    }

    /// Pixel width of a text string at the given scale (no rendering), via
    /// `font::str_width` — wide (CJK) glyphs advance two cells and Arabic
    /// shaping is accounted for, so the result matches what draw_text
    /// actually draws (2026-10-27, W7.24).  Returns 0 on null/empty,
    /// oversize, or invalid-UTF-8 input (same caps as draw_text).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_text_width(
        text_ptr: *const u8,
        text_len: u32,
        scale: u32,
    ) -> u32 {
        const GUI_MAX_TEXT_BYTES: usize = 2048;

        if text_ptr.is_null() || text_len == 0 {
            return 0;
        }

        let text_len = text_len as usize;
        if text_len > GUI_MAX_TEXT_BYTES {
            return 0;
        }

        let bytes = slice::from_raw_parts(text_ptr, text_len);
        let s = match core::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => return 0,
        };
        let sc = if scale == 0 { 1 } else { scale as usize };
        crate::kernel::font::str_width(s, sc) as u32
    }

    // ── Font library (2026-11-28) ────────────────────────────────────────────
    // Explicit-font twins of draw_text / text_width for an app's OWN text.
    // New entry points instead of extra arguments on the two above, so the
    // existing calls — and the whole `gui` toolkit, whose layout is 8-px
    // cell arithmetic — stay byte-identical.  A null, empty, malformed or
    // not-installed family name is the builtin font.

    /// The face for a family name passed from Python.
    unsafe fn gui_font_face(font_ptr: *const u8, font_len: u32) -> crate::kernel::font_lib::FaceId {
        use crate::kernel::font_lib::{self, FaceId};
        if font_ptr.is_null() || font_len == 0 || font_len as usize > 23 {
            return FaceId::BUILTIN;
        }
        let bytes = slice::from_raw_parts(font_ptr, font_len as usize);
        match core::str::from_utf8(bytes) {
            Ok(name) => font_lib::face(name),
            Err(_) => FaceId::BUILTIN,
        }
    }

    /// `_gui.draw_text_font`: draw_text in a font-library family.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_text_font(
        x: u32,
        y: u32,
        text_ptr: *const u8,
        text_len: u32,
        fg: u32,
        bg: u32,
        scale: u32,
        font_ptr: *const u8,
        font_len: u32,
        bold: u32,
    ) -> u32 {
        const GUI_MAX_TEXT_BYTES: usize = 2048;
        if text_ptr.is_null() || text_len == 0 || text_len as usize > GUI_MAX_TEXT_BYTES {
            return x;
        }
        let bytes = slice::from_raw_parts(text_ptr, text_len as usize);
        let Ok(s) = core::str::from_utf8(bytes) else {
            return x;
        };
        let bg_opt = if bg == 0 { None } else { Some(bg) };
        let sc = if scale == 0 { 1 } else { scale as usize };
        let face = gui_font_face(font_ptr, font_len);
        crate::kernel::font::draw_text(face, bold != 0, x as usize, y as usize, s, fg, bg_opt, sc)
            as u32
    }

    /// `_gui.text_width_font`: what `draw_text_font` advances.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_text_width_font(
        text_ptr: *const u8,
        text_len: u32,
        scale: u32,
        font_ptr: *const u8,
        font_len: u32,
        bold: u32,
    ) -> u32 {
        const GUI_MAX_TEXT_BYTES: usize = 2048;
        if text_ptr.is_null() || text_len == 0 || text_len as usize > GUI_MAX_TEXT_BYTES {
            return 0;
        }
        let bytes = slice::from_raw_parts(text_ptr, text_len as usize);
        let Ok(s) = core::str::from_utf8(bytes) else {
            return 0;
        };
        let sc = if scale == 0 { 1 } else { scale as usize };
        let face = gui_font_face(font_ptr, font_len);
        crate::kernel::font::text_width(face, bold != 0, s, sc) as u32
    }

    /// `_gui.fonts()` backing: copy the name of family `index` into `out`
    /// (index 0 is always `builtin`) and return its length; 0 = past the end.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_font_name(index: u32, out: *mut u8, cap: u32) -> u32 {
        if out.is_null() {
            return 0;
        }
        let name = if index == 0 {
            alloc::string::String::from(crate::kernel::font_lib::BUILTIN_NAME)
        } else {
            match crate::kernel::font_lib::list()
                .into_iter()
                .nth(index as usize - 1)
            {
                Some(info) => info.name,
                None => return 0,
            }
        };
        let n = name.len().min(cap as usize);
        core::ptr::copy_nonoverlapping(name.as_ptr(), out, n);
        n as u32
    }

    /// Draw a Win95-style raised button at (x,y) with label text.
    /// pressed=1 for sunken style.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_button(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        label_ptr: *const u8,
        label_len: u32,
        pressed: u32,
    ) {
        if label_ptr.is_null() || label_len == 0 {
            return;
        }
        let bytes = slice::from_raw_parts(label_ptr, label_len as usize);
        let s = match core::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => return,
        };
        crate::kernel::wm::draw_button(
            x as usize,
            y as usize,
            w as usize,
            h as usize,
            s,
            pressed != 0,
        );
    }

    /// Draw a Win95-style message box centred on screen.
    /// Returns 0.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_message_box(
        title_ptr: *const u8,
        title_len: u32,
        msg_ptr: *const u8,
        msg_len: u32,
        screen_w: u32,
        screen_h: u32,
    ) -> i32 {
        if title_ptr.is_null() || msg_ptr.is_null() {
            return -1;
        }
        let title = match core::str::from_utf8(slice::from_raw_parts(title_ptr, title_len as usize))
        {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let msg = match core::str::from_utf8(slice::from_raw_parts(msg_ptr, msg_len as usize)) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        crate::kernel::wm::draw_message_box(screen_w as usize, screen_h as usize, title, msg);
        0
    }

    /// Get current mouse state.
    /// Writes x, y, buttons to out pointers. Returns 0.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_mouse_state(
        out_x: *mut u32,
        out_y: *mut u32,
        out_buttons: *mut u32,
    ) -> i32 {
        // Cheap dims accessor instead of assembling a full VgaStatus on
        // every poll (this runs once per GUI loop step), and only push the
        // screen size to virtio-input when it actually changed.
        static mut LAST_INPUT_DIMS: (usize, usize) = (0, 0);
        let dims = crate::drivers::vga::mode_dims();
        if dims != LAST_INPUT_DIMS {
            crate::drivers::virtio_input::set_screen_size(dims.0, dims.1);
            LAST_INPUT_DIMS = dims;
        }
        crate::drivers::virtio_input::poll_all_foreground_gui();
        own_pointer_idle_check();
        let ms = crate::drivers::virtio_input::mouse_state();
        if !out_x.is_null() {
            *out_x = ms.x as u32;
        }
        if !out_y.is_null() {
            *out_y = ms.y as u32;
        }
        if !out_buttons.is_null() {
            *out_buttons = ms.buttons as u32;
        }
        0
    }

    /// Doze the GUI loop until input arrives or `budget_ms` elapses.
    ///
    /// The Python event loop otherwise spins at ~2500 steps/s pinning the
    /// core even when fully idle. This waits in WFE — woken every ~2 ms by
    /// the unmasked 500 Hz virtual-timer PPI (the same mechanism the wm.rs
    /// modal-dialog loop relies on) — and re-polls USB HID on each wake,
    /// since polling is the ONLY input source while a GUI app runs (nothing
    /// arrives asynchronously; see virtio_input.rs foreground notes).
    /// Returns as soon as the packed mouse word changes, a key event is
    /// buffered, or the CNTVCT deadline passes. Uses the deadline form —
    /// never a bare unbounded WFE — so a stuck event source can only cost
    /// one budget, not a hang.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_idle_wait(
        budget_ms: u32,
        seen_x: u32,
        seen_y: u32,
        seen_btns: u32,
    ) {
        if budget_ms == 0 {
            return;
        }
        let budget_ms = budget_ms.min(100); // safety clamp
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        let deadline = crate::arch::aarch64::counter_value()
            .wrapping_add((freq / 1000).saturating_mul(budget_ms as u64));
        let pack = |m: crate::drivers::virtio_input::MouseState| {
            ((m.x as u64) << 32) | ((m.y as u64) << 8) | (m.buttons as u64)
        };
        // Baseline = the state the Python step already PROCESSED (passed in
        // by the caller), NOT a fresh read: motion arriving between the
        // step's poll and this call must abort the doze immediately, or its
        // processing waits out the budget — the visible cursor stutter on
        // continuous mouse movement.
        let mut start = ((seen_x as u64) << 32) | ((seen_y as u64) << 8) | (seen_btns as u64);
        // Plan D fix round 2 (2026-11-26, review N-1): the scheduled cert
        // check-in's idle point for foreground Python / NXUI apps, which
        // hold core 0 inside `python run` so the main loop never runs.  Here
        // no Python code is mid-execution; the call gates on input idleness,
        // a measured stack budget and the safety display, rate-limits itself
        // to 1 s, and is a no-op without a configured check-in host.
        #[cfg(feature = "cert-bundle")]
        crate::kernel::cert_bundle_svc::gui_idle_tick();
        loop {
            // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
            // SSH and every medical listener offline for its whole lifetime.
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
            crate::drivers::virtio_input::poll_all_foreground_gui();
            let m = crate::drivers::virtio_input::mouse_state();
            let cur = pack(m);
            if cur != start {
                // Pure motion (buttons unchanged) with the VOP2 hardware
                // cursor active: move the cursor plane HERE (one register
                // write) and keep dozing — the interpreter does not need
                // to run ~0.5 ms of Python per USB report just to track
                // the pointer. It wakes at the doze deadline (hover/timer
                // cadence) and processes the LATEST position. Button edges
                // and key events still wake Python immediately.
                #[cfg(feature = "soc-rk3588")]
                {
                    if (cur & 0xFF) == (start & 0xFF) && crate::kernel::wm::hw_cursor_active() {
                        crate::kernel::wm::hw_cursor_move(m.x, m.y);
                        start = cur;
                        if crate::arch::aarch64::counter_value() >= deadline {
                            return;
                        }
                        crate::arch::aarch64::wait_for_event();
                        continue;
                    }
                }
                return;
            }
            if crate::drivers::virtio_input::key_event_pending() {
                return;
            }
            if crate::arch::aarch64::counter_value() >= deadline {
                return;
            }
            crate::arch::aarch64::wait_for_event();
        }
    }

    const PY_CURSOR_W: usize = 12;
    const PY_CURSOR_H: usize = 18;
    const PY_CURSOR_MAX_SCALE: usize = 8;
    const PY_CURSOR_BACKUP_W: usize = (PY_CURSOR_W + 1) * PY_CURSOR_MAX_SCALE;
    const PY_CURSOR_BACKUP_H: usize = (PY_CURSOR_H + 1) * PY_CURSOR_MAX_SCALE;
    const PY_CURSOR_BACKUP_PIXELS: usize = PY_CURSOR_BACKUP_W * PY_CURSOR_BACKUP_H;
    const PY_CURSOR_SHAPE: [[u8; PY_CURSOR_W]; PY_CURSOR_H] = [
        [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [1, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [1, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0],
        [1, 2, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0],
        [1, 2, 2, 2, 3, 1, 0, 0, 0, 0, 0, 0],
        [1, 2, 2, 2, 2, 3, 1, 0, 0, 0, 0, 0],
        [1, 2, 2, 2, 2, 2, 3, 1, 0, 0, 0, 0],
        [1, 2, 2, 2, 2, 2, 2, 3, 1, 0, 0, 0],
        [1, 2, 2, 2, 2, 2, 2, 2, 3, 1, 0, 0],
        [1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 1, 0],
        [1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 0],
        [1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 0],
        [1, 2, 2, 2, 1, 2, 1, 0, 0, 0, 0, 0],
        [1, 2, 2, 1, 0, 1, 2, 1, 0, 0, 0, 0],
        [1, 2, 1, 0, 0, 1, 2, 1, 0, 0, 0, 0],
        [1, 1, 0, 0, 0, 0, 1, 2, 1, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0],
    ];
    const PY_CURSOR_OUTLINE: u32 = 0xFF12_1824;
    const PY_CURSOR_FILL: u32 = 0xFFF3_F8FF;
    const PY_CURSOR_ACCENT: u32 = 0xFF17_1B23;
    const PY_CURSOR_SHADOW: u32 = 0x4000_0000;

    struct PythonCursorOverlay {
        active: bool,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        backup: [u32; PY_CURSOR_BACKUP_PIXELS],
    }

    static mut PY_CURSOR_OVERLAY: PythonCursorOverlay = PythonCursorOverlay {
        active: false,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        backup: [0; PY_CURSOR_BACKUP_PIXELS],
    };
    static PY_CURSOR_OVERLAY_LOCK: AtomicBool = AtomicBool::new(false);

    #[inline]
    fn lock_python_cursor_overlay() {
        while PY_CURSOR_OVERLAY_LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn unlock_python_cursor_overlay() {
        PY_CURSOR_OVERLAY_LOCK.store(false, Ordering::Release);
    }

    fn cursor_extent(scale: usize) -> (usize, usize) {
        ((PY_CURSOR_W + 1) * scale, (PY_CURSOR_H + 1) * scale)
    }

    fn fill_cursor_block(
        x: usize,
        y: usize,
        scale: usize,
        screen_w: usize,
        screen_h: usize,
        argb: u32,
    ) {
        for by in 0..scale {
            for bx in 0..scale {
                let px = x + bx;
                let py = y + by;
                if px < screen_w && py < screen_h {
                    crate::drivers::vga::set_pixel(px, py, argb);
                }
            }
        }
    }

    unsafe fn restore_python_cursor_overlay() -> Option<(usize, usize, usize, usize)> {
        if !PY_CURSOR_OVERLAY.active {
            return None;
        }
        let (screen_w, screen_h) = crate::drivers::vga::mode_dims();
        if screen_w == 0 || screen_h == 0 {
            PY_CURSOR_OVERLAY.active = false;
            return None;
        }

        let x = PY_CURSOR_OVERLAY.x.min(screen_w.saturating_sub(1));
        let y = PY_CURSOR_OVERLAY.y.min(screen_h.saturating_sub(1));
        let max_w = PY_CURSOR_BACKUP_W.min(screen_w - x);
        let max_h = PY_CURSOR_BACKUP_H.min(screen_h - y);
        let w = PY_CURSOR_OVERLAY.w.min(max_w);
        let h = PY_CURSOR_OVERLAY.h.min(max_h);
        if w == 0 || h == 0 {
            PY_CURSOR_OVERLAY.active = false;
            return None;
        }
        // Row-based restore (one display-state entry total) instead of the
        // per-pixel set_pixel loop that re-entered display state for every
        // pixel on every mouse move. The backup is tightly packed (stride w)
        // by save_rect below.
        crate::drivers::vga::restore_rect(x, y, w, h, &PY_CURSOR_OVERLAY.backup[..w * h]);
        PY_CURSOR_OVERLAY.active = false;
        Some((x, y, w, h))
    }

    unsafe fn save_python_cursor_overlay(x: usize, y: usize, w: usize, h: usize) {
        let (screen_w, screen_h) = crate::drivers::vga::mode_dims();
        if screen_w == 0 || screen_h == 0 {
            PY_CURSOR_OVERLAY.active = false;
            return;
        }
        let x = x.min(screen_w.saturating_sub(1));
        let y = y.min(screen_h.saturating_sub(1));
        let w = w.min(PY_CURSOR_BACKUP_W).min(screen_w - x);
        let h = h.min(PY_CURSOR_BACKUP_H).min(screen_h - y);
        if w == 0 || h == 0 {
            PY_CURSOR_OVERLAY.active = false;
            return;
        }

        // Row-based save (tight packing, stride w) — one display-state entry
        // instead of one per pixel. restore_python_cursor_overlay reads the
        // buffer back with the same packing.
        let saved =
            crate::drivers::vga::save_rect(x, y, w, h, &mut PY_CURSOR_OVERLAY.backup[..w * h]);
        if saved == 0 {
            PY_CURSOR_OVERLAY.active = false;
            return;
        }
        PY_CURSOR_OVERLAY.active = true;
        PY_CURSOR_OVERLAY.x = x;
        PY_CURSOR_OVERLAY.y = y;
        PY_CURSOR_OVERLAY.w = w;
        PY_CURSOR_OVERLAY.h = h;
    }

    fn draw_python_cursor_overlay(
        x: usize,
        y: usize,
        scale: usize,
        screen_w: usize,
        screen_h: usize,
    ) {
        for row in 0..PY_CURSOR_H {
            for col in 0..PY_CURSOR_W {
                if PY_CURSOR_SHAPE[row][col] == 1 {
                    let px = x + col * scale + scale;
                    let py = y + row * scale + scale;
                    if px < screen_w && py < screen_h {
                        fill_cursor_block(px, py, scale, screen_w, screen_h, PY_CURSOR_SHADOW);
                    }
                }
            }
        }

        for row in 0..PY_CURSOR_H {
            for col in 0..PY_CURSOR_W {
                let value = PY_CURSOR_SHAPE[row][col];
                if value == 0 {
                    continue;
                }
                let argb = match value {
                    1 => PY_CURSOR_OUTLINE,
                    2 => PY_CURSOR_FILL,
                    _ => PY_CURSOR_ACCENT,
                };
                let px = x + col * scale;
                let py = y + row * scale;
                if px < screen_w && py < screen_h {
                    fill_cursor_block(px, py, scale, screen_w, screen_h, argb);
                }
            }
        }
    }

    /// Draw or move the MicroPython GUI cursor using a native background-save
    /// overlay so heavy widget scenes do not redraw on plain pointer motion.
    /// Called from Python, the script now owns the pointer: the automatic
    /// pointer below stands down for the rest of this exec.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_cursor_overlay_move(x: u32, y: u32, scale: u32) {
        AUTO_POINTER.store(false, Ordering::Release);
        // Idle-hide for script-owned pointers too (gui.py apps; 2026-11-07,
        // operator repeated "cursor only visible when we move the mouse"):
        // a move call at the SAME position after the idle window is a full
        // redraw re-asserting a pointer nobody moved - skip it, so the
        // pointer stays down until the mouse really moves again.
        let now = crate::kernel::wallclock::monotonic_ms();
        let moved = OWN_POINTER_X.load(Ordering::Relaxed) != x
            || OWN_POINTER_Y.load(Ordering::Relaxed) != y;
        if moved {
            OWN_POINTER_X.store(x, Ordering::Relaxed);
            OWN_POINTER_Y.store(y, Ordering::Relaxed);
            OWN_POINTER_MOVED_MS.store(now, Ordering::Relaxed);
        } else if now.saturating_sub(OWN_POINTER_MOVED_MS.load(Ordering::Relaxed))
            >= crate::kernel::pointer_idle::HIDE_AFTER_MS
        {
            return;
        }
        OWN_POINTER_SHOWN.store(true, Ordering::Relaxed);
        OWN_POINTER_SCALE.store(scale, Ordering::Relaxed);
        // The frame that just ended already drew the software pointer here
        // (`auto_pointer_compose`): the toolkit's move after its redraw would
        // only be one more present of the same pixels.
        if !moved && !crate::kernel::wm::hw_cursor_active() {
            lock_python_cursor_overlay();
            let (sw, sh) = crate::drivers::vga::mode_dims();
            let there = PY_CURSOR_OVERLAY.active
                && PY_CURSOR_OVERLAY.x == (x as usize).min(sw.saturating_sub(1))
                && PY_CURSOR_OVERLAY.y == (y as usize).min(sh.saturating_sub(1));
            unlock_python_cursor_overlay();
            if there {
                return;
            }
        }
        cursor_overlay_move_impl(x, y, scale);
    }

    /// Script-owned pointer state (the script called `cursor_overlay_move`).
    static OWN_POINTER_X: AtomicU32 = AtomicU32::new(u32::MAX);
    static OWN_POINTER_Y: AtomicU32 = AtomicU32::new(u32::MAX);
    static OWN_POINTER_MOVED_MS: AtomicU64 = AtomicU64::new(0);
    static OWN_POINTER_SHOWN: AtomicBool = AtomicBool::new(false);
    /// Scale of the script's last move (the frame bracket redraws with it).
    static OWN_POINTER_SCALE: AtomicU32 = AtomicU32::new(1);

    /// The script owns the pointer and it is up (not idle-hidden).
    fn own_pointer_up() -> bool {
        !AUTO_POINTER.load(Ordering::Acquire) && OWN_POINTER_SHOWN.load(Ordering::Relaxed)
    }

    /// Called from the per-loop mouse poll: take a script-owned pointer down
    /// once the mouse has been still for `HIDE_AFTER_MS`.
    fn own_pointer_idle_check() {
        if AUTO_POINTER.load(Ordering::Acquire) || !OWN_POINTER_SHOWN.load(Ordering::Relaxed) {
            return;
        }
        let idle = crate::kernel::wallclock::monotonic_ms()
            .saturating_sub(OWN_POINTER_MOVED_MS.load(Ordering::Relaxed));
        if idle >= crate::kernel::pointer_idle::HIDE_AFTER_MS {
            OWN_POINTER_SHOWN.store(false, Ordering::Relaxed);
            // SAFETY: plain body call; restores the saved pixels / drops the plane.
            unsafe { cursor_overlay_clear_impl() };
        }
    }

    // ── Automatic pointer (2026-11-04) ────────────────────────────────────
    // Only scripts that called `_gui.cursor_overlay_move` themselves showed a
    // pointer: gui.py did, but none of the 17 builtin GUI templates and not
    // NXUI, so even the click-driven templates were clicked blind (operator,
    // board).  Every `_gui` loop calls `advance_frame` when idle and brackets
    // drawing with begin/end_frame, so those natives keep a pointer up for any
    // script that presented a frame, until it takes the pointer over itself
    // (any cursor_overlay_* call; gui.py does on its first move).  Sprite
    // discipline: hidden at begin_frame, re-saved and drawn after the present
    // - resetting instead after a PARTIAL present would save the pointer's own
    // pixels as background and leave trails.  On RK3588 the overlay is the
    // VOP2 cursor plane and none of this touches the framebuffer.
    static AUTO_POINTER: AtomicBool = AtomicBool::new(true);
    /// Last pointer position drawn by the automatic pointer; u32::MAX = none.
    static AUTO_POINTER_X: AtomicU32 = AtomicU32::new(u32::MAX);
    static AUTO_POINTER_Y: AtomicU32 = AtomicU32::new(u32::MAX);
    /// Idle-hide (2026-11-07): the pointer is up only while the mouse moves.
    /// `AUTO_POINTER_SHOWN` is whether it is currently drawn;
    /// `AUTO_POINTER_MOVED_MS` is the monotonic time of the last movement.
    static AUTO_POINTER_SHOWN: AtomicBool = AtomicBool::new(false);
    static AUTO_POINTER_MOVED_MS: AtomicU64 = AtomicU64::new(0);

    /// gui.py `set_ui_scale`'s table, so the automatic pointer is the size
    /// gui.py apps draw it.
    fn auto_pointer_scale(screen_h: usize) -> u32 {
        match screen_h {
            h if h >= 4320 => 5,
            h if h >= 2880 => 4,
            h if h >= 2160 => 3,
            h if h >= 720 => 2,
            _ => 1,
        }
    }

    fn auto_pointer_live() -> bool {
        AUTO_POINTER.load(Ordering::Acquire) && GUI_FRAME_PRESENTED.load(Ordering::Acquire)
    }

    /// Move the automatic pointer to the mouse position (no-op when it has not
    /// moved, before the script presented a frame, or once the script owns the
    /// pointer).  Called with a fresh `mouse_state` by `advance_frame` and the
    /// NXUI engine's input step.
    pub fn auto_pointer_tick(x: u32, y: u32) {
        if !auto_pointer_live() {
            return;
        }
        let now = crate::kernel::wallclock::monotonic_ms();
        let first = AUTO_POINTER_X.load(Ordering::Relaxed) == u32::MAX;
        let moved = AUTO_POINTER_X.load(Ordering::Relaxed) != x
            || AUTO_POINTER_Y.load(Ordering::Relaxed) != y;
        let shown = AUTO_POINTER_SHOWN.load(Ordering::Relaxed);
        let idle = now.saturating_sub(AUTO_POINTER_MOVED_MS.load(Ordering::Relaxed));
        match crate::kernel::pointer_idle::step(first, moved, shown, idle) {
            crate::kernel::pointer_idle::Step::Baseline => {
                AUTO_POINTER_X.store(x, Ordering::Relaxed);
                AUTO_POINTER_Y.store(y, Ordering::Relaxed);
                AUTO_POINTER_MOVED_MS.store(now, Ordering::Relaxed);
            }
            crate::kernel::pointer_idle::Step::Show => {
                AUTO_POINTER_X.store(x, Ordering::Relaxed);
                AUTO_POINTER_Y.store(y, Ordering::Relaxed);
                AUTO_POINTER_MOVED_MS.store(now, Ordering::Relaxed);
                AUTO_POINTER_SHOWN.store(true, Ordering::Relaxed);
                let scale = auto_pointer_scale(crate::drivers::vga::mode_dims().1);
                // SAFETY: the overlay state is serialised by its own lock.
                unsafe { cursor_overlay_move_impl(x, y, scale) };
            }
            crate::kernel::pointer_idle::Step::Hide => {
                AUTO_POINTER_SHOWN.store(false, Ordering::Relaxed);
                // SAFETY: plain body call; also drops the RK3588 cursor plane.
                unsafe { cursor_overlay_clear_impl() };
            }
            crate::kernel::pointer_idle::Step::Keep => {}
        }
    }

    /// begin_frame: take the pointer off the canvas so the frame never paints
    /// over (or saves) it.
    fn auto_pointer_hide() {
        // A script-owned software pointer (the `gui` toolkit) is taken off
        // the same way since 2026-12-18: the frame then never draws over it
        // or snapshots it, and `auto_pointer_compose` puts it back before
        // the present.  Nothing to restore under the hardware cursor plane.
        if !auto_pointer_live() && !own_pointer_up() {
            return;
        }
        lock_python_cursor_overlay();
        // SAFETY: under the overlay lock.  The restored pixels are batched
        // into the frame that begin_frame just opened.
        unsafe { restore_python_cursor_overlay() };
        unlock_python_cursor_overlay();
    }

    /// end_frame, before the present: draw the software pointer into the
    /// finished frame (begin_frame took it off, so what is saved under it is
    /// clean) and return its rectangle for the present.  `None` when no
    /// pointer is up or the hardware cursor plane has it - the caller then
    /// takes the `auto_pointer_show` path.
    fn auto_pointer_compose() -> Option<(usize, usize, usize, usize)> {
        let (screen_w, screen_h) = crate::drivers::vga::mode_dims();
        if screen_w == 0 || screen_h == 0 || crate::kernel::wm::hw_cursor_active() {
            return None;
        }
        // The automatic pointer, or the one the script moves itself (the
        // `gui` toolkit: its full redraw presented the frame without the
        // pointer and moved it back afterwards - the same pointer-less flip).
        let (x, y, scale) = if own_pointer_up() {
            (
                OWN_POINTER_X.load(Ordering::Relaxed),
                OWN_POINTER_Y.load(Ordering::Relaxed),
                OWN_POINTER_SCALE.load(Ordering::Relaxed),
            )
        } else if auto_pointer_live() && AUTO_POINTER_SHOWN.load(Ordering::Relaxed) {
            (
                AUTO_POINTER_X.load(Ordering::Relaxed),
                AUTO_POINTER_Y.load(Ordering::Relaxed),
                auto_pointer_scale(screen_h),
            )
        } else {
            return None;
        };
        if x == u32::MAX {
            return None;
        }
        let scale = (scale as usize).clamp(1, PY_CURSOR_MAX_SCALE);
        let x = (x as usize).min(screen_w - 1);
        let y = (y as usize).min(screen_h - 1);
        let (extent_w, extent_h) = cursor_extent(scale);
        let save_w = extent_w.min(screen_w - x);
        let save_h = extent_h.min(screen_h - y);
        lock_python_cursor_overlay();
        // SAFETY: under the overlay lock; the frame is still open, so these
        // writes are presented with it and not by themselves.
        unsafe {
            restore_python_cursor_overlay();
            save_python_cursor_overlay(x, y, save_w, save_h);
            draw_python_cursor_overlay(x, y, scale, screen_w, screen_h);
        }
        unlock_python_cursor_overlay();
        Some((x, y, save_w, save_h))
    }

    /// end_frame: put the pointer back over the presented frame.
    fn auto_pointer_show() {
        if !auto_pointer_live() || !AUTO_POINTER_SHOWN.load(Ordering::Relaxed) {
            return;
        }
        let (x, y) = (
            AUTO_POINTER_X.load(Ordering::Relaxed),
            AUTO_POINTER_Y.load(Ordering::Relaxed),
        );
        if x == u32::MAX {
            return;
        }
        let scale = auto_pointer_scale(crate::drivers::vga::mode_dims().1);
        // SAFETY: the overlay state is serialised by its own lock.
        unsafe { cursor_overlay_move_impl(x, y, scale) };
    }

    /// Exec epilogue: remove the automatic pointer (and the RK3588 cursor
    /// plane) and re-arm it for the next script.
    pub fn auto_pointer_end_exec() {
        if AUTO_POINTER.load(Ordering::Acquire)
            && AUTO_POINTER_X.load(Ordering::Relaxed) != u32::MAX
        {
            // SAFETY: plain FFI body call.
            unsafe { cursor_overlay_clear_impl() };
        }
        AUTO_POINTER.store(true, Ordering::Release);
        AUTO_POINTER_X.store(u32::MAX, Ordering::Relaxed);
        AUTO_POINTER_Y.store(u32::MAX, Ordering::Relaxed);
        AUTO_POINTER_SHOWN.store(false, Ordering::Relaxed);
        OWN_POINTER_X.store(u32::MAX, Ordering::Relaxed);
        OWN_POINTER_Y.store(u32::MAX, Ordering::Relaxed);
        OWN_POINTER_SHOWN.store(false, Ordering::Relaxed);
    }

    unsafe fn cursor_overlay_move_impl(x: u32, y: u32, scale: u32) {
        lock_python_cursor_overlay();
        let (screen_w, screen_h) = crate::drivers::vga::mode_dims();
        if screen_w == 0 || screen_h == 0 {
            unlock_python_cursor_overlay();
            return;
        }
        let scale = (scale as usize).clamp(1, PY_CURSOR_MAX_SCALE);
        let x = (x as usize).min(screen_w.saturating_sub(1));
        let y = (y as usize).min(screen_h.saturating_sub(1));
        // Hardware path first: the VOP2 cursor plane moves with one shadow
        // register write and never touches the framebuffer — the same cursor
        // `gui run` uses. The software save/draw/flush below stays as the
        // fallback (QEMU, plane setup failure).
        #[cfg(feature = "soc-rk3588")]
        {
            crate::kernel::wm::set_scale(screen_h);
            if crate::kernel::wm::hw_cursor_try_enable(x, y) {
                // Remove any lingering software-cursor pixels once.
                if let Some(rect) = restore_python_cursor_overlay() {
                    crate::drivers::vga::flush_rects(&[rect]);
                }
                crate::kernel::wm::hw_cursor_move(x, y);
                unlock_python_cursor_overlay();
                return;
            }
        }
        // A direct camera frame owns the screen (`vga::hold_gui_present`):
        // the SOFTWARE pointer lives in the pixel buffer, which is not
        // presented then.  The hardware pointer above is its own plane and
        // keeps moving (board 2026-12-19: returning before it hid the
        // pointer altogether).
        if crate::drivers::vga::gui_present_held() {
            unlock_python_cursor_overlay();
            return;
        }
        let (extent_w, extent_h) = cursor_extent(scale);
        let save_w = extent_w.min(screen_w - x);
        let save_h = extent_h.min(screen_h - y);
        let old_rect = restore_python_cursor_overlay();
        save_python_cursor_overlay(x, y, save_w, save_h);
        draw_python_cursor_overlay(x, y, scale, screen_w, screen_h);
        if let Some(rect) = old_rect {
            crate::drivers::vga::flush_rects(&[rect, (x, y, save_w, save_h)]);
        } else {
            crate::drivers::vga::flush_rects(&[(x, y, save_w, save_h)]);
        }
        unlock_python_cursor_overlay();
    }

    /// Mark the overlay invalid after a full redraw has already replaced the
    /// cursor pixels with a clean scene.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_cursor_overlay_reset() {
        AUTO_POINTER.store(false, Ordering::Release);
        lock_python_cursor_overlay();
        PY_CURSOR_OVERLAY.active = false;
        unlock_python_cursor_overlay();
    }

    /// Restore and remove the native cursor overlay.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_cursor_overlay_clear() {
        AUTO_POINTER.store(false, Ordering::Release);
        OWN_POINTER_SHOWN.store(false, Ordering::Relaxed);
        cursor_overlay_clear_impl();
    }

    unsafe fn cursor_overlay_clear_impl() {
        // Tear down the VOP2 hardware cursor plane if this session enabled it
        // (idempotent; the software overlay restore below covers the fallback).
        #[cfg(feature = "soc-rk3588")]
        crate::kernel::wm::hw_cursor_disable();
        lock_python_cursor_overlay();
        if let Some(rect) = restore_python_cursor_overlay() {
            crate::drivers::vga::flush_rects(&[rect]);
        }
        unlock_python_cursor_overlay();
    }

    /// Draw a raised 3D border (Win95 style).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_raised(x: u32, y: u32, w: u32, h: u32) {
        crate::kernel::wm::draw_raised_border(x as usize, y as usize, w as usize, h as usize);
    }

    /// Draw a sunken 3D border (Win95 style).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_sunken(x: u32, y: u32, w: u32, h: u32) {
        crate::kernel::wm::draw_sunken_border(x as usize, y as usize, w as usize, h as usize);
    }

    /// Blit an RGB888 pixel buffer to the screen at (x,y).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_rgb(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data_ptr: *const u8,
        data_len: u32,
    ) -> i32 {
        // Overflow-check w*h*3 — script-controlled `w`/`h` could otherwise wrap
        // to a small `needed`, pass the length guard with a short buffer, and
        // hand `draw_rgb_buffer` huge dimensions (it clamps, but fail closed
        // here regardless).
        let needed = match (w as usize)
            .checked_mul(h as usize)
            .and_then(|wh| wh.checked_mul(3))
        {
            Some(n) => n,
            None => return -1,
        };
        if data_ptr.is_null() || (data_len as usize) < needed {
            return -1;
        }
        let data = slice::from_raw_parts(data_ptr, needed);
        crate::drivers::vga::draw_rgb_buffer(x as usize, y as usize, w as usize, h as usize, data);
        0
    }

    // ── New drawing primitives ──────────────────────────────────────────

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_fill_rounded_rect(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        radius: u32,
        argb: u32,
    ) {
        crate::drivers::vga::fill_rounded_rect(
            x as usize,
            y as usize,
            w as usize,
            h as usize,
            radius as usize,
            argb,
        );
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_fill_gradient_v(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        top_argb: u32,
        bot_argb: u32,
    ) {
        crate::drivers::vga::fill_gradient_v(
            x as usize, y as usize, w as usize, h as usize, top_argb, bot_argb,
        );
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_shadow(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        offset: u32,
        layers: u32,
    ) {
        crate::drivers::vga::draw_shadow(
            x as usize,
            y as usize,
            w as usize,
            h as usize,
            offset as usize,
            layers as usize,
        );
    }

    /// Draw a horizontal line (1px height).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_hline(x: u32, y: u32, len: u32, argb: u32) {
        crate::drivers::vga::draw_hline(x as usize, y as usize, len as usize, argb);
    }

    /// Draw a vertical line (1px width).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_draw_vline(x: u32, y: u32, len: u32, argb: u32) {
        crate::drivers::vga::draw_vline(x as usize, y as usize, len as usize, argb);
    }

    /// `_gui.keys_at_open(any_key=False)`: a new window ignores ESC / ENTER /
    /// SPACE (`any_key`: every key) still held from the one before
    /// (2026-12-22).
    #[no_mangle]
    pub extern "C" fn nexusai_gui_keys_at_open(any_key: i32) {
        crate::drivers::virtio_input::window_keys_at_open(any_key != 0);
    }

    /// Pop the next keyboard event from the ring buffer.
    /// Writes code and pressed to out pointers. Returns 1 if an event
    /// was available, 0 if the ring is empty.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_pop_key(out_code: *mut u32, out_pressed: *mut u32) -> i32 {
        // Generated-GUI autostop (2026-10-28, see the statics in
        // micropython_impl): when the deadline armed for a
        // synthesis-launched app passes, return ONE synthetic ESC press so
        // the app's loop exits — this is the single choke point every
        // native `_gui` loop (and gui.py's app.run, whose pop_key() wraps
        // this FFI) blocks on, and it works headless where no keyboard
        // exists.  Checked before the poll so a drained ring cannot delay
        // the exit.
        if super::micropython_impl::generated_gui_autostop_esc_due() {
            if !out_code.is_null() {
                *out_code = 1; // ESC (set-1 scancode)
            }
            if !out_pressed.is_null() {
                *out_pressed = 1;
            }
            return 1;
        }
        // A foreground GUI session owns input and the background poll is
        // intentionally gated during it. Use the foreground variant so the
        // QEMU virtio keyboard is serviced as well as board USB HID devices.
        crate::drivers::virtio_input::poll_all_foreground_gui();
        if let Some(ev) = crate::drivers::virtio_input::pop_window_key_event() {
            if !out_code.is_null() {
                *out_code = ev.code as u32;
            }
            if !out_pressed.is_null() {
                *out_pressed = if ev.pressed { 1 } else { 0 };
            }
            1
        } else {
            0
        }
    }

    /// Check if a key is currently held down by Linux key code.
    /// Returns 1 if pressed, 0 if not.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_is_key_down(code: u32) -> i32 {
        if crate::drivers::virtio_input::is_key_down(code as u16) {
            1
        } else {
            0
        }
    }

    /// Printable character for a key event, for `_gui.key_char()`.
    ///
    /// Returns the character as a positive byte, or -1 when the keystroke is
    /// not text (a control key, an arrow, or a key RELEASE).  `pressed` is
    /// required rather than inferred: see `virtio_input::scancode_to_char`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_key_char(code: u32, pressed: u32) -> i32 {
        match crate::drivers::virtio_input::scancode_to_char(code as u16, pressed != 0) {
            Some(ch) => i32::from(ch),
            None => -1,
        }
    }

    /// Set the active display for all subsequent draw calls.
    /// Call this before `begin_frame()` to route drawing to a specific physical output.
    /// Returns 0.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_set_active_display(id: u32) -> i32 {
        crate::drivers::vga::set_active_display(id as usize);
        0
    }

    /// Return the number of successfully initialised display outputs (always ≥ 1).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_screen_count() -> u32 {
        crate::drivers::vga::display_count() as u32
    }

    // ─── GUI Customization FFI ────────────────────────────────────────────────
    // Programmable theme, desktop layout, and window management from MicroPython.

    /// Set the active built-in theme by index (0..theme_count-1).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_set_theme(idx: u32) {
        crate::kernel::wm::set_theme_by_script(idx as usize);
        crate::kernel::wm::gui_mark_dirty();
    }

    /// Cycle to the next built-in theme. Returns new theme index.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_cycle_theme() -> u32 {
        crate::kernel::wm::cycle_theme_by_script();
        crate::kernel::wm::gui_mark_dirty();
        crate::kernel::wm::theme_index() as u32
    }

    /// Return the number of built-in themes.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_theme_count() -> u32 {
        crate::kernel::wm::theme_count() as u32
    }

    /// Set one colour field of the mutable custom theme.
    /// Activates the custom theme automatically on first call.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_set_custom_theme_color(field: u32, color: u32) {
        crate::kernel::wm::set_custom_theme_color(field, color);
    }

    /// Get one colour field from the currently active theme.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_get_theme_color(field: u32) -> u32 {
        crate::kernel::wm::get_theme_color(field)
    }

    /// Initialise the custom theme from a built-in preset index.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_init_custom_theme(base_idx: u32) {
        crate::kernel::wm::init_custom_theme(base_idx as usize);
    }

    /// Activate the custom theme (use after init + colour changes).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_apply_custom_theme() {
        crate::kernel::wm::apply_custom_theme();
        crate::kernel::wm::gui_mark_dirty();
    }

    /// Deactivate the custom theme (reverts to built-in).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_deactivate_custom_theme() {
        crate::kernel::wm::deactivate_custom_theme();
        crate::kernel::wm::gui_mark_dirty();
    }

    /// Add a desktop icon. kind: 0=Computer, 1=Folder, 2=Document, 3=Settings.
    /// Returns icon index or -1 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_add_icon(
        x: u32,
        y: u32,
        label_ptr: *const u8,
        label_len: u32,
        kind: u32,
    ) -> i32 {
        let label = if label_ptr.is_null() || label_len == 0 {
            "Icon"
        } else {
            let bytes = slice::from_raw_parts(label_ptr, label_len as usize);
            core::str::from_utf8(bytes).unwrap_or("Icon")
        };
        crate::kernel::wm::gui_add_icon(x as usize, y as usize, label, kind)
    }

    /// Remove a desktop icon by index. Returns 1 on success, 0 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_remove_icon(idx: u32) -> i32 {
        if crate::kernel::wm::gui_remove_icon(idx as usize) {
            1
        } else {
            0
        }
    }

    /// Return the number of desktop icons.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_icon_count() -> u32 {
        crate::kernel::wm::gui_icon_count() as u32
    }

    /// Add a window. Returns window index or -1 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_add_window(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        title_ptr: *const u8,
        title_len: u32,
    ) -> i32 {
        let title = if title_ptr.is_null() || title_len == 0 {
            "Window"
        } else {
            let bytes = slice::from_raw_parts(title_ptr, title_len as usize);
            core::str::from_utf8(bytes).unwrap_or("Window")
        };
        crate::kernel::wm::gui_add_window(x as usize, y as usize, w as usize, h as usize, title)
    }

    /// Close a window by index. Returns 1 on success, 0 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_close_window(idx: u32) -> i32 {
        if crate::kernel::wm::gui_close_window(idx as usize) {
            1
        } else {
            0
        }
    }

    /// Move a window. Returns 1 on success, 0 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_move_window(idx: u32, x: u32, y: u32) -> i32 {
        if crate::kernel::wm::gui_move_window(idx as usize, x as usize, y as usize) {
            1
        } else {
            0
        }
    }

    /// Resize a window. Returns 1 on success, 0 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_resize_window(idx: u32, w: u32, h: u32) -> i32 {
        if crate::kernel::wm::gui_resize_window(idx as usize, w as usize, h as usize) {
            1
        } else {
            0
        }
    }

    /// Set a window title. Returns 1 on success, 0 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_set_window_title(
        idx: u32,
        title_ptr: *const u8,
        title_len: u32,
    ) -> i32 {
        let title = if title_ptr.is_null() || title_len == 0 {
            "Window"
        } else {
            let bytes = slice::from_raw_parts(title_ptr, title_len as usize);
            core::str::from_utf8(bytes).unwrap_or("Window")
        };
        if crate::kernel::wm::gui_set_window_title(idx as usize, title) {
            1
        } else {
            0
        }
    }

    /// Return the number of windows.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_window_count() -> u32 {
        crate::kernel::wm::gui_window_count() as u32
    }

    /// Focus (activate + raise) a window by index. Returns 1 on success, 0 on failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_focus_window(idx: u32) -> i32 {
        if crate::kernel::wm::gui_focus_window(idx as usize) {
            1
        } else {
            0
        }
    }

    /// Return the index of the currently active window, or u32::MAX if none focused.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_active_window() -> u32 {
        crate::kernel::wm::gui_active_window() as u32
    }

    /// Get window geometry. Writes x, y, w, h to output pointers.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_get_window_geom(
        idx: u32,
        out_x: *mut u32,
        out_y: *mut u32,
        out_w: *mut u32,
        out_h: *mut u32,
    ) {
        let (x, y, w, h) = crate::kernel::wm::gui_get_window_geom(idx as usize);
        if !out_x.is_null() {
            *out_x = x as u32;
        }
        if !out_y.is_null() {
            *out_y = y as u32;
        }
        if !out_w.is_null() {
            *out_w = w as u32;
        }
        if !out_h.is_null() {
            *out_h = h as u32;
        }
    }

    /// Force a full scene redraw on the next frame.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_mark_dirty() {
        crate::kernel::wm::gui_mark_dirty();
    }

    /// Get screen dimensions via customization API.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_get_screen_size(out_w: *mut u32, out_h: *mut u32) {
        let (w, h) = crate::kernel::wm::gui_screen_size();
        if !out_w.is_null() {
            *out_w = w as u32;
        }
        if !out_h.is_null() {
            *out_h = h as u32;
        }
    }

    // ─── Responsive-layout & frame-rate helpers ───────────────────────────────

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_responsive_width() -> u32 {
        crate::kernel::wm::gui_responsive_width() as u32
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_responsive_height() -> u32 {
        crate::kernel::wm::gui_responsive_height() as u32
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_content_padding() -> u32 {
        crate::kernel::wm::gui_content_padding() as u32
    }

    /// Writes columns, gap, padding to out pointers.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_grid_layout(
        out_cols: *mut u32,
        out_gap: *mut u32,
        out_pad: *mut u32,
    ) {
        let (cols, gap, pad) = crate::kernel::wm::gui_grid_layout();
        if !out_cols.is_null() {
            *out_cols = cols as u32;
        }
        if !out_gap.is_null() {
            *out_gap = gap as u32;
        }
        if !out_pad.is_null() {
            *out_pad = pad as u32;
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_advance_frame() {
        crate::kernel::wm::gui_advance_frame();
        // The idle branch of every `_gui` key loop: the one place a script
        // that never reads the mouse still gives the pointer a chance to move.
        if auto_pointer_live() {
            crate::drivers::virtio_input::poll_all_foreground_gui();
            let ms = crate::drivers::virtio_input::mouse_state();
            auto_pointer_tick(ms.x as u32, ms.y as u32);
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_is_input_responsive() -> i32 {
        if crate::kernel::wm::gui_is_input_responsive() {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_record_user_action() {
        crate::kernel::wm::gui_record_user_action();
    }

    /// Real monotonic time since boot, in microseconds, from the AArch64 virtual
    /// counter (`cntvct_el0`). Replaces the fake `+16`/call `ticks_ms` shim so the
    /// GUI event/animation loop paces off wall-clock instead of frame count
    /// (compositor design Layer 6 — "the correct version of the pacing fix").
    /// u128 intermediate avoids overflow for multi-day uptimes.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_monotonic_us() -> u64 {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        if freq == 0 {
            return 0;
        }
        ((crate::arch::aarch64::counter_value() as u128) * 1_000_000u128 / (freq as u128)) as u64
    }

    /// Render an opaque progress bar on the VP2 HW overlay plane at `(x,y,w,h)`
    /// filled to `pct`% (`fill` foreground, `track` background, both XRGB8888).
    /// Composites over the live UI with no full-screen software redraw; repeated
    /// calls update only the small overlay buffer. Returns 1 on success. Lets the
    /// GUI animate progress/slider widgets in hardware (GUI HW-accel Phase B).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hwbar(
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        pct: u32,
        track: u32,
        fill: u32,
    ) -> i32 {
        #[cfg(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        ))]
        {
            if crate::drivers::vop2_rk3588::hwbar(
                x as u16, y as u16, w as u16, h as u16, pct, track, fill,
            ) {
                1
            } else {
                0
            }
        }
        #[cfg(not(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        )))]
        {
            let _ = (x, y, w, h, pct, track, fill);
            0
        }
    }

    /// Tear down the HW bar overlay (disable the overlay window; route VP2 back to
    /// the live window). Returns 1 on success.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hwbar_off() -> i32 {
        #[cfg(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        ))]
        {
            if crate::drivers::vop2_rk3588::hwbar_off() {
                1
            } else {
                0
            }
        }
        #[cfg(not(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        )))]
        {
            0
        }
    }

    /// ONE-TIME HW bar overlay setup (VOP2 reconfig). Call ONCE on a quiescent
    /// display (before the GUI render loop), never per-frame. Returns 1 on success.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hwbar_setup(x: u32, y: u32, w: u32, h: u32) -> i32 {
        #[cfg(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        ))]
        {
            if crate::drivers::vop2_rk3588::hwbar_setup(x as u16, y as u16, w as u16, h as u16) {
                1
            } else {
                0
            }
        }
        #[cfg(not(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        )))]
        {
            let _ = (x, y, w, h);
            0
        }
    }

    /// PER-FRAME HW bar paint (buffer-only, no reconfig). Safe to call every frame.
    /// Returns 1 on success (0 if the overlay isn't set up).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_hwbar_paint(pct: u32, track: u32, fill: u32) -> i32 {
        #[cfg(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        ))]
        {
            if crate::drivers::vop2_rk3588::hwbar_paint(pct, track, fill) {
                1
            } else {
                0
            }
        }
        #[cfg(not(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        )))]
        {
            let _ = (pct, track, fill);
            0
        }
    }

    // ─── Animation FFI ────────────────────────────────────────────────────────
    // AnimKind encoding: 0=FadeIn, 1=FadeOut, 2=SlideInLeft, 3=SlideInRight, 4=SlideInDown

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_anim_start(win_idx: u32, kind: u32, speed: u32) {
        use crate::kernel::wm::AnimKind;
        let k = match kind {
            1 => AnimKind::FadeOut,
            2 => AnimKind::SlideInLeft,
            3 => AnimKind::SlideInRight,
            4 => AnimKind::SlideInDown,
            _ => AnimKind::FadeIn,
        };
        crate::kernel::wm::gui_anim_start(win_idx as usize, k, speed.min(256) as u16);
    }

    /// Returns count of still-active animations.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_anim_tick() -> u32 {
        crate::kernel::wm::gui_anim_tick() as u32
    }

    /// Writes translation (tx, ty) and alpha [0–256] to out pointers.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_anim_offsets(
        win_idx: u32,
        out_tx: *mut i32,
        out_ty: *mut i32,
        out_alpha: *mut i32,
    ) {
        let (tx, ty, alpha) = crate::kernel::wm::gui_anim_offsets(win_idx as usize);
        if !out_tx.is_null() {
            *out_tx = tx;
        }
        if !out_ty.is_null() {
            *out_ty = ty;
        }
        if !out_alpha.is_null() {
            *out_alpha = alpha;
        }
    }

    // ─── Scroll FFI ───────────────────────────────────────────────────────────

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scroll_set_max(view: u32, max: i32) {
        crate::kernel::wm::gui_scroll_set_max(view as usize, max);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scroll_push(view: u32, delta: i32) {
        crate::kernel::wm::gui_scroll_push(view as usize, delta);
    }

    /// Returns 1 if any scroll view is still animating.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scroll_tick() -> i32 {
        if crate::kernel::wm::gui_scroll_tick() {
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_scroll_offset(view: u32) -> i32 {
        crate::kernel::wm::gui_scroll_offset(view as usize)
    }

    // ─── Gesture / Touch FFI ─────────────────────────────────────────────────
    // Gesture encoding: 0=None, 1=Tap, 2=Hold, 3=SwipeLeft, 4=SwipeRight, 5=SwipeUp, 6=SwipeDown

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_touch_down(x: i32, y: i32) {
        crate::kernel::wm::gui_touch_down(x, y);
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_touch_move(x: i32, y: i32) {
        crate::kernel::wm::gui_touch_move(x, y);
    }

    /// Returns gesture code (see encoding above).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_touch_up() -> u32 {
        use crate::kernel::wm::Gesture;
        match crate::kernel::wm::gui_touch_up() {
            Gesture::Tap => 1,
            Gesture::Hold => 2,
            Gesture::SwipeLeft => 3,
            Gesture::SwipeRight => 4,
            Gesture::SwipeUp => 5,
            Gesture::SwipeDown => 6,
            Gesture::None => 0,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_is_holding() -> i32 {
        if crate::kernel::wm::gui_is_holding() {
            1
        } else {
            0
        }
    }

    /// Writes drag delta (dx, dy) to out pointers.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_gui_drag_delta(out_dx: *mut i32, out_dy: *mut i32) {
        let (dx, dy) = crate::kernel::wm::gui_drag_delta();
        if !out_dx.is_null() {
            *out_dx = dx;
        }
        if !out_dy.is_null() {
            *out_dy = dy;
        }
    }

    // ─── Security FFI Functions ───────────────────────────────────────────────
    // Audit, cryptography, RBAC, and configuration management (the HIPAA-safeguard
    // surface; not a compliance claim).

    /// Log audit event: (action: u32, resource_ptr: *const u8,
    /// resource_len: u32, result: u32, data_hash: u32) -> i32
    /// Returns 0 on success.
    ///
    /// The user_id is taken from the sandbox session context (not caller-supplied)
    /// to prevent Python scripts from forging audit entries on behalf of other users.
    /// Auth/config/role-change events cannot be logged from Python — those are
    /// kernel-only audit actions.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audit_log(
        action: u32,
        resource_ptr: *const u8,
        resource_len: u32,
        result: u32,
        data_hash: u32,
    ) -> i32 {
        // SBX-001 / IMPORTANT #5: explicit AuditWrite gate.  The default CLI
        // script set grants this capability (sandbox/mod.rs::register_default_script);
        // a manifest that revokes AuditWrite must actually block this entry
        // point — without an explicit check, the FFI was an open writer.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::AuditWrite,
            "audit_log",
        ) {
            return -1;
        }
        if resource_ptr.is_null() || resource_len == 0 || resource_len > 256 {
            return -1;
        }

        // Kernel-only actions are not loggable from Python to prevent forgery.
        let action = match action {
            3 => crate::kernel::audit::AuditAction::DataRead,
            4 => crate::kernel::audit::AuditAction::DataWrite,
            5 => crate::kernel::audit::AuditAction::DataDelete,
            8 => crate::kernel::audit::AuditAction::WebhookSend,
            9 => crate::kernel::audit::AuditAction::ImageProcess,
            // AuthAttempt(0)/AuthSuccess(1)/AuthFailure(2)/ConfigChange(6)/RoleChange(7)
            // are kernel-only — deny from Python.
            _ => return -1,
        };

        let result = match result {
            0 => crate::kernel::audit::AuditResult::Success,
            1 => crate::kernel::audit::AuditResult::Failure,
            2 => crate::kernel::audit::AuditResult::Denied,
            _ => return -1,
        };

        // Map caller-supplied resource name to a static string.
        let resource_bytes = core::slice::from_raw_parts(resource_ptr, resource_len as usize);
        let resource = match core::str::from_utf8(resource_bytes).ok() {
            Some("patient_data") => "patient_data",
            Some("dicom_file") => "dicom_file",
            Some("encrypted_image") => "encrypted_image",
            Some("image_hash") => "image_hash",
            Some("webhook_request") => "webhook_request",
            Some("webhook_payload") => "webhook_payload",
            Some("webhook_decrypted") => "webhook_decrypted",
            Some("webhook_delivery") => "webhook_delivery",
            Some("audit_export") => "audit_export",
            _ => "other",
        };

        // Use the sandbox session's authenticated user_id — never the caller-supplied one.
        let user_id = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        if user_id == u32::MAX {
            return -1; // No authenticated user in session — deny.
        }

        crate::kernel::audit::audit_log(user_id, action, resource, result, data_hash);
        0
    }

    /// Return the total number of audit entries logged so far: () -> u32
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audit_count() -> u32 {
        crate::kernel::audit::AUDIT_LOG.count() as u32
    }

    /// Export recent audit entries as packed 16-byte binary records.
    ///
    /// Record layout (little-endian):
    ///   [0..4]  timestamp: u32
    ///   [4..8]  user_id:   u32
    ///   [8..12] data_hash: u32
    ///   [12]    action:    u8  (0=AuthAttempt … 9=ImageProcess)
    ///   [13]    result:    u8  (0=Success, 1=Failure, 2=Denied)
    ///   [14..16] reserved (zero)
    ///
    /// `max_entries` is the maximum number of entries to export.
    /// `out_ptr` must point to a buffer of at least `max_entries * 16` bytes.
    /// `out_entries_written` receives the count actually written.
    /// Returns 0 on success, -1 on bad arguments.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audit_export(
        out_ptr: *mut u8,
        max_entries: u32,
        out_entries_written: *mut u32,
    ) -> i32 {
        // SBX-001 / IMPORTANT #6: exporting the audit trail is a privileged
        // configuration-class operation (the export contains user_ids +
        // hashed data references and shapes downstream forensic chains).
        // Gate on RbacChange — only operator-authority scripts may pull the
        // log; AuditWrite alone is intentionally insufficient.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::RbacChange,
            "audit_export",
        ) {
            return -1;
        }
        if out_ptr.is_null() || out_entries_written.is_null() || max_entries == 0 {
            return -1;
        }

        const RECORD_SIZE: usize = 16;
        let n = max_entries as usize;
        let mut scratch = alloc::vec![crate::kernel::audit::AuditEntry {
            timestamp: 0,
            user_id: 0,
            action: crate::kernel::audit::AuditAction::AuthAttempt,
            resource: "",
            result: crate::kernel::audit::AuditResult::Success,
            data_hash: 0,
            prev_entry_hash: [0u8; 32],
        }; n];

        let written = crate::kernel::audit::AUDIT_LOG.export_recent(&mut scratch);

        for (i, entry) in scratch[..written].iter().enumerate() {
            let base = out_ptr.add(i * RECORD_SIZE);
            // timestamp (4 bytes LE)
            core::ptr::copy_nonoverlapping(entry.timestamp.to_le_bytes().as_ptr(), base, 4);
            // user_id (4 bytes LE)
            core::ptr::copy_nonoverlapping(entry.user_id.to_le_bytes().as_ptr(), base.add(4), 4);
            // data_hash (4 bytes LE)
            core::ptr::copy_nonoverlapping(entry.data_hash.to_le_bytes().as_ptr(), base.add(8), 4);
            // action (1 byte)
            *base.add(12) = match entry.action {
                crate::kernel::audit::AuditAction::AuthAttempt => 0,
                crate::kernel::audit::AuditAction::AuthSuccess => 1,
                crate::kernel::audit::AuditAction::AuthFailure => 2,
                crate::kernel::audit::AuditAction::DataRead => 3,
                crate::kernel::audit::AuditAction::DataWrite => 4,
                crate::kernel::audit::AuditAction::DataDelete => 5,
                crate::kernel::audit::AuditAction::ConfigChange => 6,
                crate::kernel::audit::AuditAction::RoleChange => 7,
                crate::kernel::audit::AuditAction::WebhookSend => 8,
                crate::kernel::audit::AuditAction::ImageProcess => 9,
                crate::kernel::audit::AuditAction::SessionCreated => 10,
                crate::kernel::audit::AuditAction::SessionRefreshed => 11,
                crate::kernel::audit::AuditAction::SessionRevoked => 12,
                crate::kernel::audit::AuditAction::SessionExpired => 13,
                crate::kernel::audit::AuditAction::MfaEnroll => 14,
                crate::kernel::audit::AuditAction::MfaVerify => 15,
                crate::kernel::audit::AuditAction::CapabilityDeny => 16,
                crate::kernel::audit::AuditAction::NetDeny => 17,
                crate::kernel::audit::AuditAction::DlpBlock => 18,
                crate::kernel::audit::AuditAction::AgentRequest => 19,
                crate::kernel::audit::AuditAction::AgentToolCreated => 20,
                crate::kernel::audit::AuditAction::AgentToolReused => 21,
                crate::kernel::audit::AuditAction::AgentToolRejected => 22,
                crate::kernel::audit::AuditAction::AgentToolRun => 23,
                crate::kernel::audit::AuditAction::AgentToolRemoved => 24,
                crate::kernel::audit::AuditAction::DataExport => 25,
                crate::kernel::audit::AuditAction::SessionRotated => 26,
                crate::kernel::audit::AuditAction::StepUpGranted => 27,
                crate::kernel::audit::AuditAction::MfaLockout => 28,
                crate::kernel::audit::AuditAction::TimeSet => 29,
                crate::kernel::audit::AuditAction::SystemReset => 30,
                crate::kernel::audit::AuditAction::ConsoleCommand => 31,
                crate::kernel::audit::AuditAction::IommuFault => 32,
                crate::kernel::audit::AuditAction::AppRun => 33,
                crate::kernel::audit::AuditAction::HwBusAccess => 34,
                crate::kernel::audit::AuditAction::UsbExport => 35,
                crate::kernel::audit::AuditAction::SafetyLink => 36,
                crate::kernel::audit::AuditAction::MedStream => 37,
                crate::kernel::audit::AuditAction::Interaction => 38,
                crate::kernel::audit::AuditAction::Redundancy => 39,
                crate::kernel::audit::AuditAction::Detect => 40,
                crate::kernel::audit::AuditAction::WorldCheck => 41,
                crate::kernel::audit::AuditAction::RowsLost => 42,
            };
            // result (1 byte)
            *base.add(13) = match entry.result {
                crate::kernel::audit::AuditResult::Success => 0,
                crate::kernel::audit::AuditResult::Failure => 1,
                crate::kernel::audit::AuditResult::Denied => 2,
            };
            // reserved (2 bytes)
            *base.add(14) = 0;
            *base.add(15) = 0;
        }

        *out_entries_written = written as u32;
        0
    }

    /// Bridge from MicroPython `_audit.log(action, resource, ok)` to the
    /// kernel audit log.
    ///
    /// Returns 0 on success, -1 on invalid input (UTF-8, null pointer), -2
    /// on unknown action name (caller should not call again with that name).
    ///
    /// Action name → AuditAction mapping:
    ///   "agent_request"            → AgentRequest
    ///   "agent_tool_created"       → AgentToolCreated
    ///   "agent_tool_reused"        → AgentToolReused
    ///   "agent_tool_rejected[:R]"  → AgentToolRejected (suffix preserved as resource hash key)
    ///   "agent_tool_run"           → AgentToolRun
    ///   "agent_tool_removed"       → AgentToolRemoved
    /// Anything else → -2.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_audit_log_named(
        action_ptr: *const u8,
        action_len: u32,
        resource_ptr: *const u8,
        resource_len: u32,
        ok: i32,
    ) -> i32 {
        if action_ptr.is_null() || resource_ptr.is_null() {
            return -1;
        }
        if resource_len > 256 {
            return -1;
        }
        let action_bytes = slice::from_raw_parts(action_ptr, action_len as usize);
        let resource_bytes = slice::from_raw_parts(resource_ptr, resource_len as usize);
        let action_str = match core::str::from_utf8(action_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        // Validate UTF-8 only — the bytes are hashed by crc32 below, no slice needed.
        if core::str::from_utf8(resource_bytes).is_err() {
            return -1;
        }

        let action = if action_str == "agent_request" {
            crate::kernel::audit::AuditAction::AgentRequest
        } else if action_str == "agent_tool_created" {
            crate::kernel::audit::AuditAction::AgentToolCreated
        } else if action_str == "agent_tool_reused" {
            crate::kernel::audit::AuditAction::AgentToolReused
        } else if action_str == "agent_tool_hash_mismatch" {
            crate::kernel::audit::AuditAction::AgentToolRejected
        } else if action_str == "agent_tool_write_failed" {
            crate::kernel::audit::AuditAction::AgentToolRejected
        } else if action_str == "agent_tool_tampered" {
            crate::kernel::audit::AuditAction::AgentToolRejected
        } else if action_str.starts_with("agent_tool_rejected") {
            crate::kernel::audit::AuditAction::AgentToolRejected
        } else if action_str == "agent_tool_run" {
            crate::kernel::audit::AuditAction::AgentToolRun
        } else if action_str == "agent_tool_removed" {
            crate::kernel::audit::AuditAction::AgentToolRemoved
        } else {
            return -2;
        };

        let result = if ok != 0 {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Denied
        };

        // user_id = u32::MAX: agent actions are system-level events. There is
        // no per-session authenticated user to attribute them to until
        // CliState carries a session role; matches nexusai_llm_chat.
        // AuditEntry::resource is &'static str. The free-form Python resource
        // bytes are hashed into data_hash for traceability.
        let resource_static: &'static str = "agent_os";
        crate::kernel::audit::audit_log(
            u32::MAX,
            action,
            resource_static,
            result,
            crate::kernel::crypto::crc32(resource_bytes),
        );
        0
    }

    /// Compute SHA-256 of `data_len` bytes at `data_ptr`, write 32-byte digest
    /// to `out_ptr` (caller must provide a 32-byte buffer).
    /// Returns 0 on success, -1 on null pointer.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_sha256(
        data_ptr: *const u8,
        data_len: u32,
        out_ptr: *mut u8,
    ) -> i32 {
        if SHA256_DIAG_EMITTED.fetch_add(1, Ordering::AcqRel) < 64 {
            let core_id = crate::arch::aarch64::get_core_id();
            let current_script = crate::kernel::sandbox::current_script();
            let heap_high = crate::kernel::allocator::heap_pressure_high();
            let mut uart = drivers::uart::Uart::new();
            uart.write_line(
                format!(
                    "MP_SHA256_DIAG core={} script={} len={} data_null={} out_null={} heap_high={}",
                    core_id,
                    current_script,
                    data_len,
                    data_ptr.is_null(),
                    out_ptr.is_null(),
                    heap_high,
                )
                .as_str(),
            );
        }
        if data_ptr.is_null() || out_ptr.is_null() {
            return -1;
        }
        if super::micropython_impl::foreground_gui_session_active() {
            // Keep GUI sessions isolated from background/source hashing paths.
            return -1;
        }
        if data_len != 0 {
            let data_addr = data_ptr as usize;
            if data_addr < 0x1000 {
                // Reject obviously-invalid low addresses before building slices.
                return -1;
            }
        }
        // No heap-pressure check (removed 2026-12-28): the hash allocates
        // nothing, and with a model resident the heap sits past the
        // threshold for good, so this failed as "invalid input".
        let data = slice::from_raw_parts(data_ptr, data_len as usize);
        let digest = crate::kernel::crypto::sha256(data);
        let out = slice::from_raw_parts_mut(out_ptr, 32);
        out.copy_from_slice(&digest);
        0
    }

    // Streaming SHA-256 for `hashlib` (2026-12-22).  The hasher lives in a
    // 128-byte, 8-aligned buffer inside a MicroPython object that is freed
    // without a destructor, so it must fit there and own nothing.
    const _: () = {
        assert!(core::mem::size_of::<sha2::Sha256>() <= 128);
        assert!(core::mem::align_of::<sha2::Sha256>() <= 8);
        assert!(!core::mem::needs_drop::<sha2::Sha256>());
    };

    /// Start a hash in `state` (16 x u64, caller-owned).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_sha256_init(state: *mut u64) {
        use sha2::Digest;
        // SAFETY: the C caller passes its 128-byte, 8-aligned state buffer.
        unsafe { state.cast::<sha2::Sha256>().write(sha2::Sha256::new()) };
    }

    /// Add `len` bytes. Returns 0, or -1 on a bad pointer.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_sha256_update(
        state: *mut u64,
        data: *const u8,
        len: usize,
    ) -> i32 {
        use sha2::Digest;
        if (data as usize) < 0x1000 {
            return -1;
        }
        // SAFETY: `state` was filled by nexusai_sha256_init (the only way to
        // get the Python object); `data`/`len` come from the buffer protocol.
        unsafe {
            (*state.cast::<sha2::Sha256>()).update(slice::from_raw_parts(data, len));
        }
        0
    }

    /// Write the 32-byte digest of the data so far; the state stays usable.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_sha256_digest(state: *const u64, out: *mut u8) {
        use sha2::Digest;
        // SAFETY: as in nexusai_sha256_update; `out` is a 32-byte C array.
        unsafe {
            let digest = (*state.cast::<sha2::Sha256>()).clone().finalize();
            core::ptr::copy_nonoverlapping(digest.as_ptr(), out, 32);
        }
    }

    /// Random bytes for `os.urandom` (2026-12-22; it returned 0x42 repeated
    /// before).  Fail closed: 0, or -1 when the entropy source is not healthy,
    /// and then nothing is written.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_random_bytes(out: *mut u8, len: usize) -> i32 {
        if (out as usize) < 0x1000 {
            return -1;
        }
        // SAFETY: the C caller passes a buffer of `len` bytes it just allocated.
        let buf = unsafe { slice::from_raw_parts_mut(out, len) };
        match crate::kernel::rng::try_getrandom(buf) {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    /// Seed for the Python `random` module, which is NOT for secrets: when the
    /// entropy source refuses, the monotonic clock is good enough.
    #[no_mangle]
    pub extern "C" fn nexusai_random_seed() -> u32 {
        let mut b = [0u8; 4];
        match crate::kernel::rng::try_getrandom(&mut b) {
            Ok(()) => u32::from_le_bytes(b),
            Err(_) => crate::kernel::wallclock::monotonic_ms() as u32,
        }
    }

    /// Get HIPAA compliance status: () -> i32
    /// Returns 1 if compliant, 0 if not.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_is_hipaa_compliant() -> i32 {
        if crate::kernel::security_config::is_hipaa_compliant() {
            1
        } else {
            0
        }
    }

    /// Authenticate user: (user_id: u32, password_ptr: *const u8, password_len: u32) -> i32
    /// Returns user role (0=Admin, 1=Clinician, 2=Patient, 3=Auditor) on success,
    /// 254 if account is locked, 255 for other failures, -1 on bad input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_authenticate(
        user_id: u32,
        password_ptr: *const u8,
        password_len: u32,
    ) -> i32 {
        if password_ptr.is_null() || password_len == 0 || password_len > 256 {
            return -1;
        }

        let password = core::slice::from_raw_parts(password_ptr, password_len as usize);

        // Migrated from the unsound `user_registry_mut()` accessor — the
        // closure form acquires `USER_REGISTRY_LOCK` so we can't race
        // with another authenticator on a different core.
        let result = crate::kernel::rbac::with_user_registry_mut(|registry| {
            registry.authenticate(user_id, password)
        });

        match result {
            crate::kernel::rbac::AuthResult::Success(user) => {
                // Register an auth-level session for the freshly authenticated
                // user, bind it to the local-syscall peer sentinel, and stash
                // the token in the sandbox slot so subsequent privileged FFI
                // calls can route through the step-up gate.  Failure to mint /
                // bind a session does NOT roll back authentication — the
                // operator authenticated correctly; subsequent step-up
                // permissions will simply deny because no session token is
                // available.
                #[cfg(not(test))]
                {
                    // Session/step-up timers are elapsed-time controls: monotonic seconds, never the audit event counter (security-crypto-trust-v03, UCF TIME-001).
                    let now_s = crate::kernel::wallclock::monotonic_secs();
                    let new_session = crate::kernel::auth::session::Session::new(user_id, now_s);
                    if let Ok(token) =
                        crate::kernel::auth::session::SESSION_TABLE.register(new_session)
                    {
                        // Bind the peer identity once.  Local syscalls have
                        // no network peer — use the local-syscall sentinel.
                        // Network-borne authenticate paths (gRPC/HTTPS mTLS)
                        // SHOULD instead pass the cert digest via
                        // `current_peer_binding_from_cert` — see TODO list
                        // at the bottom of this file.
                        let binding = crate::kernel::auth::session::current_peer_binding();
                        let _ = crate::kernel::auth::session::bind_peer(&token, binding);
                        sandbox_set_active_session_token(&token);
                        sandbox_set_active_user_id(user_id);
                    }
                }
                user.role as i32
            }
            crate::kernel::rbac::AuthResult::AccountLocked => 254,
            _ => 255,
        }
    }

    /// Check permission: (user_id: u32, role: u32, perm: u32) -> i32
    /// Returns 1 if allowed, 0 if denied.
    ///
    /// Step-up: when `Permission::requires_step_up` is true for the decoded
    /// permission, this entry point routes through
    /// `UserRegistry::has_permission_with_step_up` and demands a fresh
    /// step-up grant against the sandbox-active session token (installed via
    /// `sandbox_set_active_session_token`).  Permissions that don't require
    /// step-up are unaffected — the call reduces to the regular RBAC
    /// matrix lookup.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_check_permission(
        user_id: u32,
        _role: u32, // ignored — role must be looked up from registry, never trusted from caller
        perm: u32,
    ) -> i32 {
        let perm = match perm {
            0 => crate::kernel::rbac::Permission::ReadPatientData,
            1 => crate::kernel::rbac::Permission::WritePatientData,
            2 => crate::kernel::rbac::Permission::DeletePatientData,
            3 => crate::kernel::rbac::Permission::ExportPatientData,
            4 => crate::kernel::rbac::Permission::ViewConfig,
            5 => crate::kernel::rbac::Permission::ModifyConfig,
            6 => crate::kernel::rbac::Permission::ManageUsers,
            7 => crate::kernel::rbac::Permission::ManageWebhooks,
            8 => crate::kernel::rbac::Permission::ViewAuditLog,
            9 => crate::kernel::rbac::Permission::ViewComplianceReports,
            10 => crate::kernel::rbac::Permission::ExportCompliance,
            11 => crate::kernel::rbac::Permission::RebootSystem,
            12 => crate::kernel::rbac::Permission::ViewSystemLogs,
            13 => crate::kernel::rbac::Permission::ManageEncryption,
            14 => crate::kernel::rbac::Permission::ManageAgents,
            _ => return 0,
        };

        // Bind the permission query to the AUTHENTICATED sandbox-session user,
        // never the caller-supplied `user_id` argument (a sandboxed script
        // controls its own args, so trusting it would let one script probe — or
        // have an authz decision made for — another user's permission set).
        // Deny when there is no live authenticated session.  Mirrors the
        // identity binding the `_memory` / `_medimg` FFIs use.
        let authed_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        if authed_uid == u32::MAX {
            return 0;
        }
        let _ = user_id; // ignored for access control — see above

        // Look up the role from the registry — never trust a caller-supplied role.
        // Route through the step-up-aware check so privileged permissions
        // demand a fresh MFA grant on the sandbox-active session.
        // Session/step-up timers are elapsed-time controls: monotonic seconds, never the audit event counter (security-crypto-trust-v03, UCF TIME-001).
        let now_s = crate::kernel::wallclock::monotonic_secs();
        let session_tok = sandbox_active_session_token();

        // Defence-in-depth peer-binding check: the Python FFI path is a
        // kernel-local syscall; the sandbox session was bound at
        // `nexusai_authenticate` time to `PEER_BINDING_LOCAL_SYSCALL` via
        // `current_peer_binding()`.  Re-derive that binding here and demand
        // a constant-time match against the stored value.  Mismatch means
        // the token in the sandbox slot somehow leaked to (or was replayed
        // from) a network peer between authenticate + check — terminal
        // denial + audit so the SOC sees the cross-origin replay attempt.
        //
        // Network callers (gRPC / HTTPS mTLS / SSH) currently route through
        // their own dispatch paths and do NOT yet stamp a session token
        // into the sandbox slot.  Once the cert→user mapping (TODO(auth-session-bind)
        // in https.rs / grpc.rs / sshd.rs) lands, those dispatch sites will
        // mint an `auth::session::SessionToken`, populate it via the same
        // mechanism (or a network-specific equivalent), and the
        // `verify_peer` here will guard against cross-origin token replay
        // uniformly.
        if let Some(ref tok) = session_tok {
            let expected_binding = crate::kernel::auth::session::current_peer_binding();
            if !crate::kernel::auth::session::verify_peer(tok, &expected_binding) {
                crate::kernel::refusal_svc::refused(
                    authed_uid,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "rbac_peer_binding_mismatch",
                    perm.step_up_code(),
                );
                return 0;
            }
        }

        if crate::kernel::rbac::with_user_registry(|reg| {
            reg.has_permission_with_step_up(authed_uid, perm, session_tok.as_ref(), now_s)
        }) {
            1
        } else {
            0
        }
    }

    /// CRC32 hash for audit logging: (data_ptr: *const u8, len: u32) -> u32
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_crc32(data_ptr: *const u8, len: u32) -> u32 {
        if data_ptr.is_null() || len == 0 || len > 1024 * 1024 {
            return 0;
        }
        let data = core::slice::from_raw_parts(data_ptr, len as usize);
        crate::kernel::crypto::crc32(data)
    }

    // ─── Firewall Config FFI (_firewall native module) ────────────────────────

    /// Helper: build a &str from a (ptr,len) pair passed from the C wrapper.
    unsafe fn fw_str<'a>(ptr: *const u8, len: usize) -> &'a str {
        if ptr.is_null() || len == 0 {
            return "";
        }
        match core::str::from_utf8(core::slice::from_raw_parts(ptr, len)) {
            Ok(s) => s,
            Err(_) => "",
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_is_enabled() -> i32 {
        crate::kernel::firewall::is_enabled() as i32
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_default_policy() -> i32 {
        match crate::kernel::firewall::default_policy() {
            crate::kernel::firewall::DefaultPolicy::Allow => 0,
            crate::kernel::firewall::DefaultPolicy::Drop => 1,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_rule_count() -> i32 {
        crate::kernel::firewall::rule_count() as i32
    }

    /// Returns the rule id on success, or a negative error code:
    /// -1 NotArmed, -2 ConfirmDenied, -3 BadArg, -4 Firewall error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_add_rule(
        action: *const u8,
        action_len: usize,
        proto: *const u8,
        proto_len: usize,
        src: *const u8,
        src_len: usize,
        dst: *const u8,
        dst_len: usize,
        port: *const u8,
        port_len: usize,
        comment: *const u8,
        comment_len: usize,
    ) -> i32 {
        let r = crate::kernel::fw_config::add_rule(
            fw_str(action, action_len),
            fw_str(proto, proto_len),
            fw_str(src, src_len),
            fw_str(dst, dst_len),
            fw_str(port, port_len),
            fw_str(comment, comment_len),
        );
        match r {
            Ok(id) => id as i32,
            Err(e) => fw_err_code(e),
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_remove_rule(id: u32) -> i32 {
        fw_status(crate::kernel::fw_config::remove_rule(id))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_enable_rule(id: u32, on: u32) -> i32 {
        fw_status(crate::kernel::fw_config::enable_rule(id, on != 0))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_set_enabled(on: u32) -> i32 {
        fw_status(crate::kernel::fw_config::set_enabled(on != 0))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_set_default_drop(drop: u32) -> i32 {
        fw_status(crate::kernel::fw_config::set_default_policy_drop(drop != 0))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_flush() -> i32 {
        fw_status(crate::kernel::fw_config::flush())
    }

    /// OS-command bridge entry for the `_os.run` MicroPython call. Copies
    /// captured output into `out` (truncated to `out_cap`), writes the byte
    /// count to `*out_written`, and returns the bridge status:
    /// 0 executed, -1 not-in-session, -2 reentrant-blocked, -3 autonomy-denied,
    /// -4 bad args.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_os_run(
        cmd: *const u8,
        cmd_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_written: *mut usize,
    ) -> i32 {
        if cmd.is_null() || cmd_len == 0 {
            if !out_written.is_null() {
                *out_written = 0;
            }
            return -4;
        }
        let cmd_slice = core::slice::from_raw_parts(cmd, cmd_len);
        let out_slice: &mut [u8] = if out.is_null() || out_cap == 0 {
            &mut []
        } else {
            core::slice::from_raw_parts_mut(out, out_cap)
        };
        let (rc, n) = crate::kernel::cli::agent_bridge_exec(cmd_slice, out_slice);
        if !out_written.is_null() {
            *out_written = n;
        }
        rc
    }

    fn fw_err_code(e: crate::kernel::fw_config::FwConfigError) -> i32 {
        use crate::kernel::fw_config::FwConfigError::*;
        match e {
            NotArmed => -1,
            ConfirmDenied => -2,
            BadArg => -3,
            Firewall(_) => -4,
        }
    }

    fn fw_status(r: Result<(), crate::kernel::fw_config::FwConfigError>) -> i32 {
        match r {
            Ok(()) => 0,
            Err(e) => fw_err_code(e),
        }
    }

    // ─── Medical Image Processing FFI ──────────────────────────────────────────

    /// Internal helper: verify the *sandbox session's* authenticated user holds
    /// `perm` AND the active script holds the supplied capability `cap`; logs
    /// an audit denial and returns `false` on any failure.
    ///
    /// The C ABI passes a `caller_user_id` argument to keep the existing
    /// `nexusai_mp.c` wrappers compiling, but the value is **ignored** for
    /// trust decisions — Python scripts cannot impersonate a privileged user
    /// by passing an arbitrary uid (security review CRITICAL #3).  A non-MAX
    /// value triggers a one-shot diagnostic to flag old wrappers that should
    /// be regenerated against the sandbox-aware ABI.
    #[inline]
    fn medimg_check_perm(
        caller_user_id: u32,
        cap: crate::kernel::sandbox::Capability,
        perm: crate::kernel::rbac::Permission,
        resource: &'static str,
    ) -> bool {
        // Sandbox capability gate first — blocks scripts whose manifest does
        // not authorise the PHI operation regardless of user RBAC state.
        if !crate::kernel::sandbox::check_or_audit(cap, resource) {
            return false;
        }

        // Bind to the sandbox session's authenticated user, NEVER the caller-
        // supplied parameter.  u32::MAX means "no authenticated user" — deny.
        let user_id = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        if user_id == u32::MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataRead,
                resource,
                0,
            );
            return false;
        }

        // Diagnose old MicroPython wrappers that still pass a user_id.  We
        // ignore the value but emit a one-shot ConfigChange/Denied audit so
        // the operator notices stale wrappers.  (Suppressed under cfg(test).)
        if caller_user_id != u32::MAX && caller_user_id != user_id {
            #[cfg(not(test))]
            {
                static WARNED: core::sync::atomic::AtomicBool =
                    core::sync::atomic::AtomicBool::new(false);
                if WARNED
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    crate::kernel::refusal_svc::refused(
                        user_id,
                        crate::kernel::audit::AuditAction::ConfigChange,
                        "medimg_ffi_caller_user_id_ignored",
                        caller_user_id,
                    );
                }
            }
        }

        if crate::kernel::rbac::with_user_registry(|reg| reg.has_permission(user_id, perm)) {
            return true;
        }
        crate::kernel::refusal_svc::refused(
            user_id,
            crate::kernel::audit::AuditAction::DataRead,
            resource,
            0,
        );
        false
    }

    /// Create blank medical image: (width: u32, height: u32, user_id: u32) -> i32
    /// Returns image ID (>= 0) on success, -1 on error, -2 on permission denied.
    /// Requires WritePatientData permission.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_create(width: u32, height: u32, user_id: u32) -> i32 {
        // SBX-001 / CRITICAL #3: ignore caller-supplied user_id, gate on the
        // sandbox session identity instead.  The parameter is retained only
        // to keep the existing C ABI compiling.
        let _ = user_id;
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiWrite,
            crate::kernel::rbac::Permission::WritePatientData,
            "medimg_create",
        ) {
            return -2;
        }
        match crate::kernel::medimg::MedicalImage::new(width as usize, height as usize) {
            Ok(img) => crate::kernel::medimg::registry_insert(img),
            Err(_) => -1,
        }
    }

    /// Source-image integrity (2026-12-10): a filter never replaces the image
    /// it read.  The result goes into a NEW registry slot, marked derived,
    /// and its handle is returned; the source stays as it was.  Before this
    /// the filters overwrote the source handle in place, so a processed
    /// image could pass for the original.  -1 on a failed filter or a full
    /// registry (free handles with `nexusai_medimg_free`).
    fn medimg_insert_derived(
        filtered: Option<
            Result<crate::kernel::medimg::MedicalImage, crate::kernel::medimg::ImageError>,
        >,
    ) -> i32 {
        match filtered {
            Some(Ok(mut new_img)) => {
                new_img.derived = true;
                crate::kernel::medimg::registry_insert(new_img)
            }
            _ => -1,
        }
    }

    /// Free an image handle: (image_handle: i32) -> i32, 0 on success, -1
    /// for an unknown handle, -2 on permission denied.  Derived images take their own registry slots,
    /// so a script that filters in a loop frees what it no longer needs.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_free(image_handle: i32) -> i32 {
        // Same gate as the filters: only a session that may work on the
        // images may drop one.
        if !medimg_check_perm(
            u32::MAX,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::WritePatientData,
            "medimg_free",
        ) {
            return -2;
        }
        if crate::kernel::medimg::registry_remove(image_handle) {
            0
        } else {
            -1
        }
    }

    /// Apply grayscale conversion: (image_handle: i32, user_id: u32) -> i32
    /// Returns the DERIVED image's handle (>= 0) on success, -1 on error, -2 on permission denied.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_grayscale(image_handle: i32, user_id: u32) -> i32 {
        // SBX-001 / CRITICAL #3: trust the sandbox session, not the caller arg.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::WritePatientData,
            "grayscale_convert",
        ) {
            return -2;
        }
        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let filtered =
            crate::kernel::medimg::with_image(image_handle, |img| img.to_grayscale(trusted_uid));
        medimg_insert_derived(filtered)
    }

    /// Apply Gaussian blur: (image_handle: i32, user_id: u32) -> i32
    /// Returns the DERIVED image's handle (>= 0) on success, -1 on error, -2 on permission denied.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_blur(image_handle: i32, user_id: u32) -> i32 {
        // SBX-001 / CRITICAL #3: trust the sandbox session, not the caller arg.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::WritePatientData,
            "blur_filter",
        ) {
            return -2;
        }
        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let filtered = crate::kernel::medimg::with_image(image_handle, |img| img.blur(trusted_uid));
        medimg_insert_derived(filtered)
    }

    /// Apply Sobel edge detection: (image_handle: i32, user_id: u32) -> i32
    /// Returns the DERIVED image's handle (>= 0) on success, -1 on error, -2 on permission denied.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_sobel_edges(image_handle: i32, user_id: u32) -> i32 {
        // SBX-001 / CRITICAL #3: trust the sandbox session, not the caller arg.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::WritePatientData,
            "edge_detection",
        ) {
            return -2;
        }
        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let filtered = crate::kernel::medimg::with_image(image_handle, |img| {
            img.sobel_edge_detection(trusted_uid)
        });
        medimg_insert_derived(filtered)
    }

    /// Encrypt image at rest.
    ///
    /// Signature: (image_handle: i32, user_id: u32,
    ///             out_data_ptr: *mut *mut u8, out_len: *mut u32) -> i32
    ///
    /// Returns 0 on success, -1 on error, -2 on permission denied.
    /// On success sets `*out_data_ptr` / `*out_len`; caller must call
    /// `nexusai_medimg_free_buffer(ptr, len)` when done.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_encrypt(
        image_handle: i32,
        user_id: u32,
        out_data_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if out_data_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        // SBX-001 / CRITICAL #3: encryption-at-rest is a PHI write operation;
        // trust the sandbox session identity, not the caller arg.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiWrite,
            crate::kernel::rbac::Permission::WritePatientData,
            "encrypted_image",
        ) {
            return -2;
        }

        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let encrypted_opt = crate::kernel::medimg::with_image(image_handle, |img| {
            crate::kernel::medimg::encrypt_image(img, trusted_uid)
        });

        match encrypted_opt {
            Some(Ok(encrypted)) => {
                let len = encrypted.len();
                let boxed: alloc::boxed::Box<[u8]> = encrypted.into_boxed_slice();
                *out_data_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
                *out_len = len as u32;
                0
            }
            _ => -1,
        }
    }

    /// Resize + ImageNet/SigLIP-normalise raw RGB pixel bytes for a
    /// vision transformer (MedGemma 4B's SigLIP, future ViTs).
    ///
    /// Arguments:
    /// * `src_ptr` / `src_len` — raw RGB uint8 bytes, row-major,
    ///   `src_h × src_w × 3`.
    /// * `src_w`, `src_h` — input dimensions.
    /// * `target` — both output width and height (vision encoders are
    ///   square: 224, 384, 448, 896, 1024).
    /// * `norm_kind` — 0 = SigLIP (mean=std=0.5), 1 = ImageNet-CLIP.
    /// * `out_len_ptr` — receives the FP32 length on success
    ///   (= `target * target * 3`).
    ///
    /// Returns: pointer to a FP32 buffer of length `target * target * 3`
    /// floats (= `target * target * 12` bytes), or null on failure.
    /// Caller MUST free with `nexusai_vision_free_f32(ptr, len)`.
    ///
    /// Pairs with `kernel::vision_preprocess::image_preprocess_rgb_to_f32`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_vision_preprocess_rgb(
        src_ptr: *const u8,
        src_len: u32,
        src_w: u32,
        src_h: u32,
        target: u32,
        norm_kind: u32,
        out_len_ptr: *mut u32,
    ) -> *mut f32 {
        use crate::kernel::vision_preprocess::{
            image_preprocess_rgb_to_f32, IMAGENET_CLIP_MEAN, IMAGENET_CLIP_STD, SIGLIP_MEAN,
            SIGLIP_STD,
        };
        if src_ptr.is_null() || out_len_ptr.is_null() {
            return core::ptr::null_mut();
        }
        let src = core::slice::from_raw_parts(src_ptr, src_len as usize);
        let (mean, std) = match norm_kind {
            0 => (SIGLIP_MEAN, SIGLIP_STD),
            1 => (IMAGENET_CLIP_MEAN, IMAGENET_CLIP_STD),
            _ => return core::ptr::null_mut(),
        };
        match image_preprocess_rgb_to_f32(
            src,
            src_w as usize,
            src_h as usize,
            target as usize,
            mean,
            std,
        ) {
            Ok(v) => {
                let len = v.len();
                // Leak the Vec to give the caller a stable pointer; freed
                // via `nexusai_vision_free_f32` when Python is done.
                let boxed: alloc::boxed::Box<[f32]> = v.into_boxed_slice();
                let ptr = alloc::boxed::Box::into_raw(boxed) as *mut f32;
                *out_len_ptr = len as u32;
                ptr
            }
            Err(_) => core::ptr::null_mut(),
        }
    }

    /// Free a buffer previously returned by `nexusai_vision_preprocess_rgb`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_vision_free_f32(ptr: *mut f32, len: u32) {
        if !ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut(ptr, len as usize);
            drop(alloc::boxed::Box::from_raw(slice as *mut [f32]));
        }
    }

    /// Free a buffer previously returned by `nexusai_medimg_encrypt`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_free_buffer(ptr: *mut u8, len: u32) {
        if !ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut(ptr, len as usize);
            drop(alloc::boxed::Box::from_raw(slice as *mut [u8]));
        }
    }

    /// Decrypt image: (encrypted_ptr: *const u8, encrypted_len: u32, user_id: u32) -> i32
    /// Returns image handle (>= 0) on success, -1 on error, -2 on permission denied.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_decrypt(
        encrypted_ptr: *const u8,
        encrypted_len: u32,
        user_id: u32,
    ) -> i32 {
        if encrypted_ptr.is_null() || encrypted_len == 0 {
            return -1;
        }
        // SBX-001 / CRITICAL #3: trust the sandbox session, not the caller arg.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::ReadPatientData,
            "encrypted_image",
        ) {
            return -2;
        }

        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let encrypted = core::slice::from_raw_parts(encrypted_ptr, encrypted_len as usize);

        match crate::kernel::medimg::decrypt_image(encrypted, trusted_uid) {
            Ok(pixel_data) => {
                // Reconstruct a MedicalImage from the raw pixel buffer.
                // The pixel count must be a perfect square (or we derive dims from context).
                // For now: assume square image; production would encode dims in ciphertext header.
                let total = pixel_data.len();
                // Integer square root via Newton's method (no_std safe).
                let side = {
                    if total == 0 {
                        0
                    } else {
                        let mut x = total;
                        let mut y = (x + 1) / 2;
                        while y < x {
                            x = y;
                            y = (x + total / x) / 2;
                        }
                        x
                    }
                };
                let (w, h) = if side * side == total {
                    (side, side)
                } else {
                    (total, 1)
                };
                match crate::kernel::medimg::MedicalImage::from_raw(w, h, &pixel_data) {
                    Ok(img) => crate::kernel::medimg::registry_insert(img),
                    Err(_) => -1,
                }
            }
            Err(_) => -1,
        }
    }

    /// Get image hash (HMAC-SHA256): (image_handle: i32, user_id: u32, out_hash_ptr: *mut u8) -> i32
    /// out_hash_ptr must point to a buffer of at least 32 bytes.
    /// Returns 0 on success, -1 on error, -2 on permission denied.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_hash(
        image_handle: i32,
        user_id: u32,
        out_hash_ptr: *mut u8,
    ) -> i32 {
        if out_hash_ptr.is_null() {
            return -1;
        }
        // SBX-001 / CRITICAL #3: trust the sandbox session, not the caller arg.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::ReadPatientData,
            "image_hash",
        ) {
            return -2;
        }

        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let result = crate::kernel::medimg::with_image(image_handle, |img| {
            crate::kernel::medimg::hash_image(img, trusted_uid)
        });

        match result {
            Some(Ok(hash)) => {
                // SAFETY: caller guarantees out_hash_ptr points to >= 32 bytes.
                let out = core::slice::from_raw_parts_mut(out_hash_ptr, 32);
                out.copy_from_slice(&hash);
                0
            }
            _ => -1,
        }
    }

    /// Get image dimensions: (image_handle: i32, out_width: *mut u32, out_height: *mut u32) -> i32
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_dims(
        image_handle: i32,
        out_width: *mut u32,
        out_height: *mut u32,
    ) -> i32 {
        if out_width.is_null() || out_height.is_null() {
            return -1;
        }

        let result = crate::kernel::medimg::with_image(image_handle, |img| {
            (img.width as u32, img.height as u32)
        });

        match result {
            Some((w, h)) => {
                *out_width = w;
                *out_height = h;
                0
            }
            None => -1,
        }
    }

    /// Parse DICOM file: (data_ptr: *const u8, data_len: u32, user_id: u32) -> i32
    /// Returns image handle (>= 0) on success, -1 on error, -2 on permission denied.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medimg_dicom_parse(
        data_ptr: *const u8,
        data_len: u32,
        user_id: u32,
    ) -> i32 {
        if data_ptr.is_null() || data_len == 0 {
            return -1;
        }
        // SBX-001 / CRITICAL #3: trust the sandbox session, not the caller arg.
        // DICOM parsing reads PHI from the input buffer; gate on PhiRead.
        if !medimg_check_perm(
            user_id,
            crate::kernel::sandbox::Capability::PhiRead,
            crate::kernel::rbac::Permission::WritePatientData,
            "dicom_file",
        ) {
            return -2;
        }

        let trusted_uid = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        let dicom_data = core::slice::from_raw_parts(data_ptr, data_len as usize);

        match crate::kernel::medimg::DicomImage::from_file_data(dicom_data, trusted_uid) {
            Ok(dicom) => {
                // Convert the DICOM pixel buffer into a MedicalImage and insert into registry.
                let w = dicom.width as usize;
                let h = dicom.height as usize;
                match crate::kernel::medimg::MedicalImage::from_raw(w, h, &dicom.pixels) {
                    Ok(img) => crate::kernel::medimg::registry_insert(img),
                    Err(_) => -1,
                }
            }
            Err(_) => -1,
        }
    }

    // ─── Secure Webhooks FFI ──────────────────────────────────────────────────────

    /// Register webhook endpoint: (endpoint_id: u32, url_ptr: *const u8, url_len: u32) -> i32
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_register(
        endpoint_id: u32,
        url_ptr: *const u8,
        url_len: u32,
    ) -> i32 {
        if url_ptr.is_null() || url_len == 0 || url_len > 512 {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "ffi_webhook_register",
        ) {
            return -1;
        }

        let url = core::slice::from_raw_parts(url_ptr, url_len as usize);
        let manager = crate::kernel::webhook::webhook_manager_mut();

        match manager.register(endpoint_id, url) {
            Ok(_) => 0,
            Err(_) => -1,
        }
    }

    /// Unregister webhook endpoint: (endpoint_id: u32) -> i32
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_unregister(endpoint_id: u32) -> i32 {
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "ffi_webhook_unregister",
        ) {
            return -1;
        }
        let manager = crate::kernel::webhook::webhook_manager_mut();
        match manager.unregister(endpoint_id) {
            Ok(_) => 0,
            Err(_) => -1,
        }
    }

    /// Get webhook endpoint count: () -> u32
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_count() -> u32 {
        let manager = crate::kernel::webhook::webhook_manager();
        manager.endpoint_count as u32
    }

    /// Deliver webhook event: (endpoint_id: u32, event_type_ptr: *const u8, event_type_len: u32,
    ///                         payload_ptr: *const u8, payload_len: u32, user_id: u32) -> i32
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_send(
        endpoint_id: u32,
        event_type_ptr: *const u8,
        event_type_len: u32,
        payload_ptr: *const u8,
        payload_len: u32,
        user_id: u32,
    ) -> i32 {
        if event_type_ptr.is_null() || event_type_len == 0 || payload_ptr.is_null() {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "ffi_webhook_send",
        ) {
            return -1;
        }

        let event_type = core::slice::from_raw_parts(event_type_ptr, event_type_len as usize);
        let payload = core::slice::from_raw_parts(payload_ptr, payload_len as usize);

        // DP-002 egress check: classify the payload and require explicit
        // `PhiWrite` capability for anything that is not confidently
        // non-PHI.  `Classification::for_payload` is fail-closed — empty,
        // ambiguous, FHIR-/HL7-/DICOM-shaped payloads all return
        // `Phi`/`Unknown`, which the gate blocks unless the caller has
        // been granted `PhiWrite`.  The audit log records the block with
        // a CRC32 over a fixed marker so cleartext payload bytes never
        // reach the audit store.
        let class = crate::kernel::data_class::Classification::for_payload(payload);
        let blocked = matches!(
            class,
            crate::kernel::data_class::Classification::Phi
                | crate::kernel::data_class::Classification::Unknown
                | crate::kernel::data_class::Classification::Restricted
        );
        if blocked && !crate::kernel::sandbox::check(crate::kernel::sandbox::Capability::PhiWrite) {
            #[cfg(not(test))]
            crate::kernel::refusal_svc::refused(
                user_id,
                crate::kernel::audit::AuditAction::DlpBlock,
                "webhook_phi_gate",
                crate::kernel::crypto::crc32(b"webhook_phi_gate_block"),
            );
            return -1;
        }

        let event = match crate::kernel::webhook::WebhookEvent::new(
            endpoint_id,
            event_type,
            payload,
            user_id,
        ) {
            Ok(e) => e,
            Err(_) => return -1,
        };

        match crate::kernel::webhook::deliver_webhook(&event, user_id) {
            Ok(_result) => 0,
            Err(_) => -1,
        }
    }

    /// Sign webhook request: (payload_ptr: *const u8, payload_len: u32, user_id: u32,
    ///                        out_sig_ptr: *mut u8) -> i32
    /// out_sig_ptr must be at least 32 bytes.
    /// Returns 0 on success, -1 on error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_sign(
        payload_ptr: *const u8,
        payload_len: u32,
        user_id: u32,
        out_sig_ptr: *mut u8,
    ) -> i32 {
        if payload_ptr.is_null() || payload_len == 0 || out_sig_ptr.is_null() {
            return -1;
        }

        let payload = core::slice::from_raw_parts(payload_ptr, payload_len as usize);

        match crate::kernel::webhook::sign_webhook_request(payload, user_id) {
            Ok((signature, _)) => {
                // Copy signature to output
                core::ptr::copy_nonoverlapping(
                    signature.as_ptr(),
                    out_sig_ptr,
                    crate::kernel::crypto::HMAC_SIZE,
                );
                0
            }
            Err(_) => -1,
        }
    }

    /// Encrypt webhook payload.
    ///
    /// Signature: (payload_ptr, payload_len, user_id,
    ///             out_ptr: *mut *mut u8, out_len: *mut u32) -> i32
    ///
    /// On success sets `*out_ptr` / `*out_len`; caller must free with
    /// `nexusai_webhook_free_buffer(ptr, len)`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_encrypt(
        payload_ptr: *const u8,
        payload_len: u32,
        user_id: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if payload_ptr.is_null() || payload_len == 0 || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }

        let payload = core::slice::from_raw_parts(payload_ptr, payload_len as usize);

        match crate::kernel::webhook::encrypt_webhook_payload(payload, user_id) {
            Ok(encrypted) => {
                let len = encrypted.len();
                let boxed: alloc::boxed::Box<[u8]> = encrypted.into_boxed_slice();
                *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
                *out_len = len as u32;
                0
            }
            Err(_) => -1,
        }
    }

    /// Free a buffer previously returned by `nexusai_webhook_encrypt`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_free_buffer(ptr: *mut u8, len: u32) {
        if !ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut(ptr, len as usize);
            drop(alloc::boxed::Box::from_raw(slice as *mut [u8]));
        }
    }

    /// Decrypt webhook payload.
    ///
    /// Signature: (encrypted_ptr, encrypted_len, user_id,
    ///             out_ptr: *mut *mut u8, out_len: *mut u32) -> i32
    ///
    /// On success sets `*out_ptr` / `*out_len`; caller must free with
    /// `nexusai_webhook_free_buffer(ptr, len)`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_webhook_decrypt(
        encrypted_ptr: *const u8,
        encrypted_len: u32,
        user_id: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if encrypted_ptr.is_null() || encrypted_len == 0 || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }

        let encrypted = core::slice::from_raw_parts(encrypted_ptr, encrypted_len as usize);

        match crate::kernel::webhook::decrypt_webhook_payload(encrypted, user_id) {
            Ok(payload) => {
                let len = payload.len();
                let boxed: alloc::boxed::Box<[u8]> = payload.into_boxed_slice();
                *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
                *out_len = len as u32;
                0
            }
            Err(_) => -1,
        }
    }

    // ─── FHIR R4 builders ─────────────────────────────────────────────────────

    // LINK-STABILITY (2026-09): every `nexusai_*` medical FFI symbol below is
    // referenced UNCONDITIONALLY by the MicroPython C shim
    // (micropython_port/nexusai_mp.c), so the symbol must exist in every
    // kernel link — including images built without the medical features.
    // Each function therefore has two cfg'd definitions: the real body under
    // its protocol feature, and a stub (same ABI, always returns -1) under
    // the negation.  Feature-off scripts get a runtime FFI failure instead of
    // a link error.

    /// Build a FHIR R4 Observation JSON payload.
    ///
    /// All string arguments are (ptr, len) byte-slice pairs.
    /// On success writes the result into `*out_ptr`/`*out_len`.
    /// Caller must free the buffer with `nexusai_fhir_free_buffer(ptr, len)`.
    #[cfg(feature = "fhir-r4")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fhir_build_observation(
        id_ptr: *const u8,
        id_len: u32,
        patient_ref_ptr: *const u8,
        patient_ref_len: u32,
        code_ptr: *const u8,
        code_len: u32,
        code_sys_ptr: *const u8,
        code_sys_len: u32,
        display_ptr: *const u8,
        display_len: u32,
        value_ptr: *const u8,
        value_len: u32,
        unit_ptr: *const u8,
        unit_len: u32,
        unit_code_ptr: *const u8,
        unit_code_len: u32,
        status_ptr: *const u8,
        status_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        // SBX-001: FHIR Observation embeds patient identifiers + clinical
        // values — emitting one is a PHI write event.  Default-deny.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::PhiWrite,
            "fhir_build_observation",
        ) {
            return -1;
        }
        if id_ptr.is_null()
            || patient_ref_ptr.is_null()
            || code_ptr.is_null()
            || code_sys_ptr.is_null()
            || display_ptr.is_null()
            || value_ptr.is_null()
            || unit_ptr.is_null()
            || unit_code_ptr.is_null()
            || status_ptr.is_null()
            || out_ptr.is_null()
            || out_len.is_null()
        {
            return -1;
        }
        macro_rules! to_str {
            ($ptr:expr, $len:expr) => {
                match core::str::from_utf8(core::slice::from_raw_parts($ptr, $len as usize)) {
                    Ok(s) => s,
                    Err(_) => return -1,
                }
            };
        }
        let obs = crate::kernel::fhir::FhirObservation {
            id: to_str!(id_ptr, id_len),
            patient_ref: to_str!(patient_ref_ptr, patient_ref_len),
            code: to_str!(code_ptr, code_len),
            code_system: to_str!(code_sys_ptr, code_sys_len),
            display: to_str!(display_ptr, display_len),
            value: to_str!(value_ptr, value_len),
            unit: to_str!(unit_ptr, unit_len),
            unit_code: to_str!(unit_code_ptr, unit_code_len),
            status: to_str!(status_ptr, status_len),
        };
        let result = crate::kernel::fhir::build_observation(&obs);
        let len = result.len();
        let boxed: alloc::boxed::Box<[u8]> = result.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-FHIR images — see LINK-STABILITY note above.  Keeps the
    /// symbol the MicroPython shim links against; always fails the call.
    #[cfg(not(feature = "fhir-r4"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fhir_build_observation(
        id_ptr: *const u8,
        id_len: u32,
        patient_ref_ptr: *const u8,
        patient_ref_len: u32,
        code_ptr: *const u8,
        code_len: u32,
        code_sys_ptr: *const u8,
        code_sys_len: u32,
        display_ptr: *const u8,
        display_len: u32,
        value_ptr: *const u8,
        value_len: u32,
        unit_ptr: *const u8,
        unit_len: u32,
        unit_code_ptr: *const u8,
        unit_code_len: u32,
        status_ptr: *const u8,
        status_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    /// Build a FHIR R4 Bundle from pre-serialised Observation JSON byte slices.
    ///
    /// `entries_ptrs` / `entries_lens` are parallel arrays of `entry_count` elements.
    /// Caller sends individual observation JSONs (e.g. from `nexusai_fhir_build_observation`)
    /// to be wrapped in a transaction Bundle.
    /// Free result with `nexusai_fhir_free_buffer(ptr, len)`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fhir_build_bundle_raw(
        id_ptr: *const u8,
        id_len: u32,
        entries_ptrs: *const *const u8,
        entries_lens: *const u32,
        entry_count: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        // SBX-001: bundles aggregate Observations (PHI) for transmission;
        // gate on PhiWrite so the bundle constructor cannot bypass the
        // per-observation gate by composing pre-serialised buffers.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::PhiWrite,
            "fhir_build_bundle_raw",
        ) {
            return -1;
        }
        if id_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        if entry_count > 0 && (entries_ptrs.is_null() || entries_lens.is_null()) {
            return -1;
        }
        let id_bytes = core::slice::from_raw_parts(id_ptr, id_len as usize);
        let id = match core::str::from_utf8(id_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        // SECURITY: `id` is written UNESCAPED into the Bundle JSON below, so a
        // sandboxed caller could otherwise inject `"`/`\` to forge arbitrary
        // Bundle structure (then ship it off-device via the webhook FFI). The
        // FHIR `id` datatype is restricted to `[A-Za-z0-9-.]{1,64}`; enforce
        // that grammar here so the unescaped write can never break out.
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
        {
            return -1;
        }

        // Build the bundle JSON manually: pre-built observation bytes → Bundle.
        let n = entry_count as usize;
        let mut out_buf = alloc::vec::Vec::new();
        out_buf.extend_from_slice(b"{\"resourceType\":\"Bundle\",\"id\":");
        // `id` is validated to the FHIR id grammar above, so the unescaped
        // quoted write is safe.
        out_buf.push(b'"');
        out_buf.extend_from_slice(id.as_bytes());
        out_buf.push(b'"');
        out_buf.extend_from_slice(b",\"type\":\"transaction\",\"entry\":[");
        for i in 0..n {
            if i > 0 {
                out_buf.push(b',');
            }
            let obs_ptr = *entries_ptrs.add(i);
            let obs_len = *entries_lens.add(i) as usize;
            if obs_ptr.is_null() {
                return -1;
            }
            let obs_bytes = core::slice::from_raw_parts(obs_ptr, obs_len);
            out_buf.extend_from_slice(b"{\"resource\":");
            out_buf.extend_from_slice(obs_bytes);
            out_buf.push(b'}');
        }
        out_buf.extend_from_slice(b"]}");
        let len = out_buf.len();
        let boxed: alloc::boxed::Box<[u8]> = out_buf.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Free a buffer allocated by `nexusai_fhir_build_observation`,
    /// `nexusai_fhir_build_bundle_raw`, `nexusai_hl7_build_oru_r01` or
    /// `nexusai_medproto_call`.  Zeroed first (2026-12-24): most of them hold
    /// patient data, and freed memory is not cleared.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fhir_free_buffer(ptr: *mut u8, len: u32) {
        if !ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut(ptr, len as usize);
            zeroize::Zeroize::zeroize(&mut *slice);
            drop(alloc::boxed::Box::from_raw(slice as *mut [u8]));
        }
    }

    // ─── HL7 v2 builder ───────────────────────────────────────────────────────

    /// Build an HL7 v2.5.1 ORU^R01 message.
    ///
    /// OBX flat arrays: each of the 5 arrays (`value_types`, `loinc_codes`,
    /// `loinc_names`, `values`, `units`) has `obs_count` elements.
    /// Free result with `nexusai_fhir_free_buffer(ptr, len)`.
    #[cfg(feature = "hl7-v2")]
    #[no_mangle]
    #[allow(clippy::too_many_arguments)]
    pub unsafe extern "C" fn nexusai_hl7_build_oru_r01(
        // MSH fields
        sending_app_ptr: *const u8,
        sending_app_len: u32,
        sending_fac_ptr: *const u8,
        sending_fac_len: u32,
        recv_app_ptr: *const u8,
        recv_app_len: u32,
        recv_fac_ptr: *const u8,
        recv_fac_len: u32,
        msg_id_ptr: *const u8,
        msg_id_len: u32,
        // PID fields
        patient_id_ptr: *const u8,
        patient_id_len: u32,
        last_ptr: *const u8,
        last_len: u32,
        first_ptr: *const u8,
        first_len: u32,
        dob_ptr: *const u8,
        dob_len: u32,
        // OBR fields
        placer_id_ptr: *const u8,
        placer_id_len: u32,
        obs_id_ptr: *const u8,
        obs_id_len: u32,
        obs_nm_ptr: *const u8,
        obs_nm_len: u32,
        // OBX parallel arrays
        vtypes_ptrs: *const *const u8,
        vtypes_lens: *const u32,
        lcodes_ptrs: *const *const u8,
        lcodes_lens: *const u32,
        lnames_ptrs: *const *const u8,
        lnames_lens: *const u32,
        values_ptrs: *const *const u8,
        values_lens: *const u32,
        units_ptrs: *const *const u8,
        units_lens: *const u32,
        obs_count: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        // SBX-001: HL7 ORU^R01 emits PID + OBX segments containing patient
        // identifiers and observation values — PHI write event, default-deny.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::PhiWrite,
            "hl7_build_oru_r01",
        ) {
            return -1;
        }
        if sending_app_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        macro_rules! to_str {
            ($ptr:expr, $len:expr) => {
                match core::str::from_utf8(core::slice::from_raw_parts($ptr, $len as usize)) {
                    Ok(s) => s,
                    Err(_) => return -1,
                }
            };
        }
        let n = obs_count as usize;
        if n > 0
            && (vtypes_ptrs.is_null()
                || lcodes_ptrs.is_null()
                || lnames_ptrs.is_null()
                || values_ptrs.is_null()
                || units_ptrs.is_null())
        {
            return -1;
        }
        let mut observations: alloc::vec::Vec<crate::kernel::hl7::Hl7Observation<'_>> =
            alloc::vec::Vec::new();
        for i in 0..n {
            let vt = to_str!(*vtypes_ptrs.add(i), *vtypes_lens.add(i));
            let lc = to_str!(*lcodes_ptrs.add(i), *lcodes_lens.add(i));
            let ln = to_str!(*lnames_ptrs.add(i), *lnames_lens.add(i));
            let val = to_str!(*values_ptrs.add(i), *values_lens.add(i));
            let unt = to_str!(*units_ptrs.add(i), *units_lens.add(i));
            observations.push(crate::kernel::hl7::Hl7Observation {
                set_id: (i + 1) as u32,
                value_type: vt,
                loinc_code: lc,
                loinc_name: ln,
                value: val,
                units: unt,
                result_status: "F",
            });
        }
        let msg = crate::kernel::hl7::Hl7Message {
            sending_app: to_str!(sending_app_ptr, sending_app_len),
            sending_facility: to_str!(sending_fac_ptr, sending_fac_len),
            receiving_app: to_str!(recv_app_ptr, recv_app_len),
            recv_facility: to_str!(recv_fac_ptr, recv_fac_len),
            msg_control_id: to_str!(msg_id_ptr, msg_id_len),
            patient_id: to_str!(patient_id_ptr, patient_id_len),
            patient_last: to_str!(last_ptr, last_len),
            patient_first: to_str!(first_ptr, first_len),
            dob: to_str!(dob_ptr, dob_len),
            obs_placer_id: to_str!(placer_id_ptr, placer_id_len),
            obs_universal_id: to_str!(obs_id_ptr, obs_id_len),
            obs_universal_nm: to_str!(obs_nm_ptr, obs_nm_len),
            observations: &observations,
        };
        // -2 = wall clock unset (UCF TIME-001); the Python shim returns None.
        let result = match crate::kernel::hl7::build_oru_r01(&msg) {
            Ok(r) => r,
            Err(_) => return -2,
        };
        let len = result.len();
        let boxed: alloc::boxed::Box<[u8]> = result.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-HL7 images — see LINK-STABILITY note above.
    #[cfg(not(feature = "hl7-v2"))]
    #[allow(unused_variables)]
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_hl7_build_oru_r01(
        // MSH fields
        sending_app_ptr: *const u8,
        sending_app_len: u32,
        sending_fac_ptr: *const u8,
        sending_fac_len: u32,
        recv_app_ptr: *const u8,
        recv_app_len: u32,
        recv_fac_ptr: *const u8,
        recv_fac_len: u32,
        msg_id_ptr: *const u8,
        msg_id_len: u32,
        // PID fields
        patient_id_ptr: *const u8,
        patient_id_len: u32,
        last_ptr: *const u8,
        last_len: u32,
        first_ptr: *const u8,
        first_len: u32,
        dob_ptr: *const u8,
        dob_len: u32,
        // OBR fields
        placer_id_ptr: *const u8,
        placer_id_len: u32,
        obs_id_ptr: *const u8,
        obs_id_len: u32,
        obs_nm_ptr: *const u8,
        obs_nm_len: u32,
        // OBX parallel arrays
        vtypes_ptrs: *const *const u8,
        vtypes_lens: *const u32,
        lcodes_ptrs: *const *const u8,
        lcodes_lens: *const u32,
        lnames_ptrs: *const *const u8,
        lnames_lens: *const u32,
        values_ptrs: *const *const u8,
        values_lens: *const u32,
        units_ptrs: *const *const u8,
        units_lens: *const u32,
        obs_count: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    // ─── MLLP helpers ───────────────────────────────────────────────────────

    // ─── Medical message channels (2026-12-06; `_medchan`) ───────────────────
    //
    // Thin FFI over `med_chan_svc`, which holds every access rule (agent
    // origin, capability, operator switch, one reader).  Ungated: on an image
    // without a listener's feature `open` answers ENODEV, so no link stubs
    // are needed.  Return convention: 0 / count on success, -errno on error.

    /// `_medchan.proto(op, data)`: the medical parsers and checkers for the
    /// Python shims (`kernel::med_py`).  0 and a buffer on success (free
    /// with `nexusai_fhir_free_buffer`), -errno otherwise.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medproto_call(
        op: u32,
        data: *const u8,
        data_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        use crate::kernel::med_chan_svc as svc;
        if out_ptr.is_null() || out_len.is_null() || (data.is_null() && data_len != 0) {
            return -svc::EINVAL;
        }
        let input: &[u8] = if data_len == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(data, data_len as usize)
        };
        match crate::kernel::med_py::call(op, input) {
            Ok(mut v) => {
                let Ok(len) = u32::try_from(v.len()) else {
                    return -svc::EINVAL;
                };
                // Shrinking a vector may move it and leave the reply in freed
                // memory (2026-12-24): the answers about patients are copied
                // and the vector zeroed; a DICOM reply is large and is not.
                let boxed: alloc::boxed::Box<[u8]> = if op >= crate::kernel::med_py::OP_REMOTE_FHIR
                {
                    let b = alloc::boxed::Box::from(v.as_slice());
                    zeroize::Zeroize::zeroize(&mut v);
                    b
                } else {
                    v.into_boxed_slice()
                };
                *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
                *out_len = len;
                0
            }
            Err(e) => -e,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_open(kind: u32) -> i32 {
        use crate::kernel::med_chan_svc as svc;
        let Some(k) = svc::Kind::from_u32(kind) else {
            return -svc::EINVAL;
        };
        match svc::open(k) {
            Ok(()) => 0,
            Err(e) => -e,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_close(kind: u32) {
        use crate::kernel::med_chan_svc as svc;
        if let Some(k) = svc::Kind::from_u32(kind) {
            svc::close(k);
        }
    }

    /// 1 = a message of `*len` bytes waits, 0 = nothing, negative = -errno.
    /// Nothing is taken: the caller allocates its buffer from this FIRST, so
    /// running out of memory cannot lose a message or its held MLLP ACK
    /// (security review 2026-12-06).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_peek_len(kind: u32, len: *mut u32) -> i32 {
        use crate::kernel::med_chan_svc as svc;
        if len.is_null() {
            return -svc::EINVAL;
        }
        let Some(k) = svc::Kind::from_u32(kind) else {
            return -svc::EINVAL;
        };
        match svc::peek_len(k) {
            Ok(Some(n)) => {
                *len = n as u32;
                1
            }
            Ok(None) => 0,
            Err(e) => -e,
        }
    }

    /// Copy the next message into the caller's buffer (`cap` bytes, sized
    /// from `nexusai_medchan_peek_len`).  1 = copied (`*out_len` bytes), 0 =
    /// nothing waiting, negative = -errno (EAGAIN: it no longer fits — not
    /// taken).  The kernel's own copy is zeroed here and never crosses the
    /// FFI.  `peer` receives `med_chan::PEER_LEN` (32) bytes.  On MLLP the
    /// held AA is queued by this call.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_recv_into(
        kind: u32,
        buf: *mut u8,
        cap: u32,
        out_len: *mut u32,
        conn: *mut u64,
        peer: *mut u8,
    ) -> i32 {
        use crate::kernel::med_chan_svc as svc;
        if out_len.is_null() || conn.is_null() || peer.is_null() || (buf.is_null() && cap != 0) {
            return -svc::EINVAL;
        }
        let Some(k) = svc::Kind::from_u32(kind) else {
            return -svc::EINVAL;
        };
        let mut msg = match svc::recv_fitting(k, cap as usize) {
            Ok(Some(m)) => m,
            Ok(None) => return 0,
            Err(e) => return -e,
        };
        *conn = msg.conn.to_u64();
        core::ptr::copy_nonoverlapping(msg.peer.as_ptr(), peer, crate::kernel::med_chan::PEER_LEN);
        let len = msg.data.len();
        if len > 0 {
            core::ptr::copy_nonoverlapping(msg.data.as_ptr(), buf, len);
        }
        *out_len = len as u32;
        crate::kernel::med_chan::zeroize(&mut msg.data);
        1
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_send(
        kind: u32,
        conn: u64,
        ptr: *const u8,
        len: u32,
    ) -> i32 {
        use crate::kernel::med_chan_svc as svc;
        let Some(k) = svc::Kind::from_u32(kind) else {
            return -svc::EINVAL;
        };
        if ptr.is_null() {
            return -svc::EINVAL;
        }
        let data = slice::from_raw_parts(ptr, len as usize);
        match svc::send(k, conn, data) {
            Ok(()) => 0,
            Err(e) => -e,
        }
    }

    /// Fills up to `max` entries; returns the count or -errno.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_peers(
        kind: u32,
        conns: *mut u64,
        peers: *mut u8,
        max: u32,
    ) -> i32 {
        use crate::kernel::med_chan::PEER_LEN;
        use crate::kernel::med_chan_svc as svc;
        let Some(k) = svc::Kind::from_u32(kind) else {
            return -svc::EINVAL;
        };
        if conns.is_null() || peers.is_null() {
            return -svc::EINVAL;
        }
        let mut list = alloc::vec::Vec::new();
        if let Err(e) = svc::peers(k, &mut list) {
            return -e;
        }
        let n = core::cmp::min(list.len(), max as usize);
        for (i, (id, p)) in list.iter().take(n).enumerate() {
            *conns.add(i) = id.to_u64();
            core::ptr::copy_nonoverlapping(p.as_ptr(), peers.add(i * PEER_LEN), PEER_LEN);
        }
        n as i32
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_medchan_status(
        kind: u32,
        dropped: *mut u32,
        pending: *mut u32,
    ) -> i32 {
        use crate::kernel::med_chan_svc as svc;
        let Some(k) = svc::Kind::from_u32(kind) else {
            return -svc::EINVAL;
        };
        if dropped.is_null() || pending.is_null() {
            return -svc::EINVAL;
        }
        match svc::status(k) {
            Ok((d, p)) => {
                *dropped = d;
                *pending = p;
                0
            }
            Err(e) => -e,
        }
    }

    #[cfg(feature = "mllp")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mllp_wrap(
        payload_ptr: *const u8,
        payload_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if payload_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        let payload = slice::from_raw_parts(payload_ptr, payload_len as usize);
        let framed = match crate::kernel::mllp::mllp_wrap(payload) {
            Ok(v) => v,
            Err(_) => {
                // Surface oversize / OOM as a generic FFI failure. The caller
                // must check the return code; *out_ptr / *out_len are left
                // untouched on the error path.
                return -1;
            }
        };
        let len = framed.len();
        let boxed: alloc::boxed::Box<[u8]> = framed.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-MLLP images — see LINK-STABILITY note above.
    #[cfg(not(feature = "mllp"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mllp_wrap(
        payload_ptr: *const u8,
        payload_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "mllp")]
    #[no_mangle]
    #[allow(clippy::too_many_arguments)]
    pub unsafe extern "C" fn nexusai_mllp_build_ack(
        sending_app_ptr: *const u8,
        sending_app_len: u32,
        sending_fac_ptr: *const u8,
        sending_fac_len: u32,
        receiving_app_ptr: *const u8,
        receiving_app_len: u32,
        recv_fac_ptr: *const u8,
        recv_fac_len: u32,
        msg_id_ptr: *const u8,
        msg_id_len: u32,
        orig_id_ptr: *const u8,
        orig_id_len: u32,
        ack_code: u32,
        text_ptr: *const u8,
        text_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if sending_app_ptr.is_null()
            || sending_fac_ptr.is_null()
            || receiving_app_ptr.is_null()
            || recv_fac_ptr.is_null()
            || msg_id_ptr.is_null()
            || orig_id_ptr.is_null()
            || text_ptr.is_null()
            || out_ptr.is_null()
            || out_len.is_null()
        {
            return -1;
        }
        macro_rules! to_str {
            ($ptr:expr, $len:expr) => {
                match core::str::from_utf8(slice::from_raw_parts($ptr, $len as usize)) {
                    Ok(s) => s,
                    Err(_) => return -1,
                }
            };
        }
        let ack_code = match ack_code {
            0 => crate::kernel::mllp::AckCode::ApplicationAccept,
            1 => crate::kernel::mllp::AckCode::ApplicationError,
            2 => crate::kernel::mllp::AckCode::ApplicationReject,
            _ => return -1,
        };
        let text = if text_len == 0 {
            None
        } else {
            Some(to_str!(text_ptr, text_len))
        };
        let params = crate::kernel::mllp::AckParams {
            sending_app: to_str!(sending_app_ptr, sending_app_len),
            sending_facility: to_str!(sending_fac_ptr, sending_fac_len),
            receiving_app: to_str!(receiving_app_ptr, receiving_app_len),
            recv_facility: to_str!(recv_fac_ptr, recv_fac_len),
            msg_control_id: to_str!(msg_id_ptr, msg_id_len),
            orig_control_id: to_str!(orig_id_ptr, orig_id_len),
            ack_code,
            text,
        };
        let ack = match crate::kernel::mllp::build_ack(&params) {
            Ok(a) => a,
            Err(_) => return -2, // wall clock unset (UCF TIME-001)
        };
        let len = ack.len();
        let boxed: alloc::boxed::Box<[u8]> = ack.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-MLLP images — see LINK-STABILITY note above.
    #[cfg(not(feature = "mllp"))]
    #[allow(unused_variables)]
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_mllp_build_ack(
        sending_app_ptr: *const u8,
        sending_app_len: u32,
        sending_fac_ptr: *const u8,
        sending_fac_len: u32,
        receiving_app_ptr: *const u8,
        receiving_app_len: u32,
        recv_fac_ptr: *const u8,
        recv_fac_len: u32,
        msg_id_ptr: *const u8,
        msg_id_len: u32,
        orig_id_ptr: *const u8,
        orig_id_len: u32,
        ack_code: u32,
        text_ptr: *const u8,
        text_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    // ─── IEEE 11073 helpers ────────────────────────────────────────────────

    #[cfg(feature = "ieee-11073")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ieee11073_build_aarq(
        system_id_ptr: *const u8,
        system_id_len: u32,
        specialization: u32,
        config_id: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if system_id_ptr.is_null() || out_ptr.is_null() || out_len.is_null() || system_id_len != 8 {
            return -1;
        }
        let system_id_slice = slice::from_raw_parts(system_id_ptr, 8);
        let mut system_id = [0u8; 8];
        system_id.copy_from_slice(system_id_slice);
        // 2026-12-12: the codes are the nomenclature profile codes
        // (ieee11073::DeviceSpecialization), no longer invented 104xx-style
        // numbers; micropython_port/ieee11073.py carries the same values.
        let Some(specialization) = u16::try_from(specialization)
            .ok()
            .and_then(crate::kernel::ieee11073::DeviceSpecialization::from_u16)
        else {
            return -1;
        };
        let pdu =
            crate::kernel::ieee11073::build_aarq(&system_id, specialization, config_id as u16);
        let len = pdu.len();
        let boxed: alloc::boxed::Box<[u8]> = pdu.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-IEEE-11073 images — see LINK-STABILITY note above.
    #[cfg(not(feature = "ieee-11073"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ieee11073_build_aarq(
        system_id_ptr: *const u8,
        system_id_len: u32,
        specialization: u32,
        config_id: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "ieee-11073")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ieee11073_build_prst_measurements(
        invoke_id: u32,
        mdc_codes_ptr: *const u32,
        units_ptr: *const u16,
        values_ptr: *const i16,
        precisions_ptr: *const u8,
        count: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        let count = count as usize;
        if count > 0
            && (mdc_codes_ptr.is_null()
                || units_ptr.is_null()
                || values_ptr.is_null()
                || precisions_ptr.is_null())
        {
            return -1;
        }
        let codes = slice::from_raw_parts(mdc_codes_ptr, count);
        let units = slice::from_raw_parts(units_ptr, count);
        let values = slice::from_raw_parts(values_ptr, count);
        let precisions = slice::from_raw_parts(precisions_ptr, count);
        let mut measurements: alloc::vec::Vec<crate::kernel::ieee11073::Measurement> =
            alloc::vec::Vec::new();
        for i in 0..count {
            measurements.push(crate::kernel::ieee11073::Measurement {
                mdc_code: codes[i],
                mdc_unit: units[i],
                value: values[i],
                precision: precisions[i],
            });
        }
        let pdu =
            crate::kernel::ieee11073::build_prst_measurements(invoke_id as u16, &measurements);
        let len = pdu.len();
        let boxed: alloc::boxed::Box<[u8]> = pdu.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-IEEE-11073 images — see LINK-STABILITY note above.
    #[cfg(not(feature = "ieee-11073"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ieee11073_build_prst_measurements(
        invoke_id: u32,
        mdc_codes_ptr: *const u32,
        units_ptr: *const u16,
        values_ptr: *const i16,
        precisions_ptr: *const u8,
        count: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "ieee-11073")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ieee11073_build_rlrq(
        reason: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        let pdu = crate::kernel::ieee11073::build_rlrq(reason as u16);
        let len = pdu.len();
        let boxed: alloc::boxed::Box<[u8]> = pdu.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-IEEE-11073 images — see LINK-STABILITY note above.
    #[cfg(not(feature = "ieee-11073"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_ieee11073_build_rlrq(
        reason: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    // ─── DICOM helpers ──────────────────────────────────────────────────────

    #[cfg(feature = "dicom")]
    #[no_mangle]
    #[allow(clippy::too_many_arguments)]
    pub unsafe extern "C" fn nexusai_dicom_build_associate_rq(
        calling_ae_ptr: *const u8,
        calling_ae_len: u32,
        called_ae_ptr: *const u8,
        called_ae_len: u32,
        sop_class_ptr: *const u8,
        sop_class_len: u32,
        transfer_syntax_ptr: *const u8,
        transfer_syntax_len: u32,
        max_pdu_length: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        // SBX-001: A-ASSOCIATE-RQ is a wire-format PDU intended for outbound
        // DICOM negotiation — gate on NetworkOut so a script without network
        // capability cannot stage outbound DICOM traffic.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "dicom_associate_rq",
        ) {
            return -1;
        }
        if calling_ae_ptr.is_null()
            || called_ae_ptr.is_null()
            || sop_class_ptr.is_null()
            || transfer_syntax_ptr.is_null()
            || out_ptr.is_null()
            || out_len.is_null()
        {
            return -1;
        }
        macro_rules! to_str {
            ($ptr:expr, $len:expr) => {
                match core::str::from_utf8(slice::from_raw_parts($ptr, $len as usize)) {
                    Ok(s) => s,
                    Err(_) => return -1,
                }
            };
        }
        let transfer_syntax = to_str!(transfer_syntax_ptr, transfer_syntax_len);
        let transfer_syntaxes = [transfer_syntax];
        let pres_contexts = [crate::kernel::dicom::PresContextProposal {
            id: 1,
            abstract_syntax: to_str!(sop_class_ptr, sop_class_len),
            transfer_syntaxes: &transfer_syntaxes,
        }];
        let params = crate::kernel::dicom::AssociateRqParams {
            calling_ae: to_str!(calling_ae_ptr, calling_ae_len),
            called_ae: to_str!(called_ae_ptr, called_ae_len),
            pres_contexts: &pres_contexts,
            max_pdu_length,
        };
        let pdu = match crate::kernel::dicom::build_associate_rq(&params) {
            Ok(v) => v,
            Err(_) => return -1,
        };
        let len = pdu.len();
        let boxed: alloc::boxed::Box<[u8]> = pdu.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-DICOM images — see LINK-STABILITY note above.
    #[cfg(not(feature = "dicom"))]
    #[allow(unused_variables)]
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_dicom_build_associate_rq(
        calling_ae_ptr: *const u8,
        calling_ae_len: u32,
        called_ae_ptr: *const u8,
        called_ae_len: u32,
        sop_class_ptr: *const u8,
        sop_class_len: u32,
        transfer_syntax_ptr: *const u8,
        transfer_syntax_len: u32,
        max_pdu_length: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "dicom")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_dicom_build_cecho_rq(
        message_id: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        // SBX-001: C-ECHO-RQ is an outbound DICOM ping; gate on NetworkOut.
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "dicom_cecho_rq",
        ) {
            return -1;
        }
        if out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        let pdu = crate::kernel::dicom::build_cecho_rq(message_id as u16);
        let len = pdu.len();
        let boxed: alloc::boxed::Box<[u8]> = pdu.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-DICOM images — see LINK-STABILITY note above.
    #[cfg(not(feature = "dicom"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_dicom_build_cecho_rq(
        message_id: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    // ─── SMART on FHIR helpers ──────────────────────────────────────────────

    #[cfg(feature = "smart-on-fhir")]
    #[no_mangle]
    #[allow(clippy::too_many_arguments)]
    pub unsafe extern "C" fn nexusai_smart_build_jwt_assertion(
        iss_ptr: *const u8,
        iss_len: u32,
        sub_ptr: *const u8,
        sub_len: u32,
        aud_ptr: *const u8,
        aud_len: u32,
        jti_ptr: *const u8,
        jti_len: u32,
        exp: u64,
        private_key_ptr: *const u8,
        private_key_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if iss_ptr.is_null()
            || sub_ptr.is_null()
            || aud_ptr.is_null()
            || jti_ptr.is_null()
            || private_key_ptr.is_null()
            || out_ptr.is_null()
            || out_len.is_null()
            || private_key_len != 32
        {
            return -1;
        }
        macro_rules! to_str {
            ($ptr:expr, $len:expr) => {
                match core::str::from_utf8(slice::from_raw_parts($ptr, $len as usize)) {
                    Ok(s) => s,
                    Err(_) => return -1,
                }
            };
        }
        let mut private_key = [0u8; 32];
        private_key.copy_from_slice(slice::from_raw_parts(private_key_ptr, 32));
        let claims = crate::kernel::smart_auth::SmartJwtClaims {
            iss: to_str!(iss_ptr, iss_len),
            sub: to_str!(sub_ptr, sub_len),
            aud: to_str!(aud_ptr, aud_len),
            jti: to_str!(jti_ptr, jti_len),
            exp,
        };
        let jwt = match crate::kernel::smart_auth::build_jwt_assertion(&claims, &private_key) {
            Ok(v) => v,
            Err(_) => return -1,
        };
        let len = jwt.len();
        let boxed: alloc::boxed::Box<[u8]> = jwt.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-SMART-on-FHIR images — see LINK-STABILITY note above.
    #[cfg(not(feature = "smart-on-fhir"))]
    #[allow(unused_variables)]
    #[allow(clippy::too_many_arguments)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_build_jwt_assertion(
        iss_ptr: *const u8,
        iss_len: u32,
        sub_ptr: *const u8,
        sub_len: u32,
        aud_ptr: *const u8,
        aud_len: u32,
        jti_ptr: *const u8,
        jti_len: u32,
        exp: u64,
        private_key_ptr: *const u8,
        private_key_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "smart-on-fhir")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_build_token_request_body(
        assertion_ptr: *const u8,
        assertion_len: u32,
        scope_ptr: *const u8,
        scope_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if assertion_ptr.is_null() || scope_ptr.is_null() || out_ptr.is_null() || out_len.is_null()
        {
            return -1;
        }
        let assertion = slice::from_raw_parts(assertion_ptr, assertion_len as usize);
        let scope = match core::str::from_utf8(slice::from_raw_parts(scope_ptr, scope_len as usize))
        {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let req = crate::kernel::smart_auth::SmartTokenRequest { scope };
        let body = crate::kernel::smart_auth::build_token_request_body(assertion, &req);
        let len = body.len();
        let boxed: alloc::boxed::Box<[u8]> = body.into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = len as u32;
        0
    }

    /// Stub for non-SMART-on-FHIR images — see LINK-STABILITY note above.
    #[cfg(not(feature = "smart-on-fhir"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_build_token_request_body(
        assertion_ptr: *const u8,
        assertion_len: u32,
        scope_ptr: *const u8,
        scope_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "smart-on-fhir")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_parse_access_token(
        json_ptr: *const u8,
        json_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if json_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        let json = slice::from_raw_parts(json_ptr, json_len as usize);
        let token = match crate::kernel::smart_auth::parse_access_token(json) {
            Some(v) => v.as_bytes(),
            None => return -1,
        };
        let boxed: alloc::boxed::Box<[u8]> = alloc::vec::Vec::from(token).into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = token.len() as u32;
        0
    }

    /// Stub for non-SMART-on-FHIR images — see LINK-STABILITY note above.
    #[cfg(not(feature = "smart-on-fhir"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_parse_access_token(
        json_ptr: *const u8,
        json_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "smart-on-fhir")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_parse_token_type(
        json_ptr: *const u8,
        json_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        if json_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
            return -1;
        }
        let json = slice::from_raw_parts(json_ptr, json_len as usize);
        let token_type = match crate::kernel::smart_auth::parse_token_type(json) {
            Some(v) => v.as_bytes(),
            None => return -1,
        };
        let boxed: alloc::boxed::Box<[u8]> = alloc::vec::Vec::from(token_type).into_boxed_slice();
        *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
        *out_len = token_type.len() as u32;
        0
    }

    /// Stub for non-SMART-on-FHIR images — see LINK-STABILITY note above.
    #[cfg(not(feature = "smart-on-fhir"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_parse_token_type(
        json_ptr: *const u8,
        json_len: u32,
        out_ptr: *mut *mut u8,
        out_len: *mut u32,
    ) -> i32 {
        -1
    }

    #[cfg(feature = "smart-on-fhir")]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_parse_expires_in(
        json_ptr: *const u8,
        json_len: u32,
    ) -> i32 {
        if json_ptr.is_null() {
            return -1;
        }
        let json = slice::from_raw_parts(json_ptr, json_len as usize);
        match crate::kernel::smart_auth::parse_expires_in(json) {
            Some(v) => v as i32,
            None => -1,
        }
    }

    /// Stub for non-SMART-on-FHIR images — see LINK-STABILITY note above.
    #[cfg(not(feature = "smart-on-fhir"))]
    #[allow(unused_variables)]
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_smart_parse_expires_in(
        json_ptr: *const u8,
        json_len: u32,
    ) -> i32 {
        -1
    }

    /// Bridge from MicroPython `_llm.chat(system, user, max_tokens)` to the
    /// kernel's configured remote LLM (Azure OpenAI / OpenAI).
    ///
    /// Returns:
    ///   >= 0 — bytes written into out_buf
    ///   -1   — invalid pointer / utf-8 / out_buf too small (no bytes written)
    ///   -2   — neither remote nor local LLM is available
    ///   -3   — LLM call failed (network/parse/decode) — see audit log
    ///
    /// Routing matches `agent_control::planner_infer` and the console-chat
    /// path: when `llm_runtime::priority()` permits remote AND remote is
    /// configured, the remote API is tried first; otherwise (or on remote
    /// failure) the on-device engine is used. Only the remote leg is audited
    /// as `DataExport` — local inference stays on-device and is HIPAA-safe
    /// by construction.
    ///
    /// Reports whether `_llm.chat` will dispatch to the remote endpoint on
    /// the next call.  Mirrors the gate inside `nexusai_llm_chat`:
    /// `priority.allows_remote() && llm_remote::is_configured_cached()`.
    /// `agent_os.answer()` reads this to pick the structured-CoT system
    /// prompt only when a remote-capable model will actually run.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_llm_is_remote_active() -> i32 {
        let priority = crate::kernel::llm_runtime::priority();
        if priority.allows_remote() && crate::kernel::llm_remote::is_configured_cached() {
            1
        } else {
            0
        }
    }

    /// Autonomy gate for the script-facing LLM/agent FFIs (2026-09-11).
    /// DEFAULT_SCRIPT_ID now carries NetworkOut so `_llm.chat`,
    /// `_llm.vision_chat`, and `_agent.ask` are reachable from Python; the
    /// compensating control is that they only execute while agent autonomy
    /// is Staged or Full — Advisory/Off means the operator has not
    /// delegated LLM access to scripts.  Mirrors the CLI's
    /// `console_current_autonomy_mode` semantics: without the
    /// agent-control feature the device behaves as Full.
    fn ffi_llm_autonomy_allows() -> bool {
        if !crate::kernel::agent_control::feature_available() {
            return true;
        }
        matches!(
            crate::kernel::agent_control::status().autonomy_mode,
            crate::kernel::agent_control::AutonomyMode::Staged
                | crate::kernel::agent_control::AutonomyMode::Full
        )
    }

    /// The hash recorded is CRC32 of the user prompt — never the prompt text.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_llm_chat(
        sys_ptr: *const u8,
        sys_len: u32,
        user_ptr: *const u8,
        user_len: u32,
        max_tokens: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if sys_ptr.is_null() || user_ptr.is_null() || out_buf.is_null() || out_buf_len == 0 {
            return -1;
        }
        let sys_bytes = slice::from_raw_parts(sys_ptr, sys_len as usize);
        let user_bytes = slice::from_raw_parts(user_ptr, user_len as usize);
        let sys_str = match core::str::from_utf8(sys_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let user_str = match core::str::from_utf8(user_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };

        let priority = crate::kernel::llm_runtime::priority();
        let remote_allowed =
            priority.allows_remote() && crate::kernel::llm_remote::is_configured_cached();
        // An app that was given patient records (2026-12-24): no digest of
        // what it says in any row, and no remote model.  Refused, not quietly
        // answered by the local one: the app has to know.
        let held =
            crate::kernel::llm_engine::records_held() || crate::kernel::private_line::active();
        let prompt_hash = if held {
            0
        } else {
            crate::kernel::crypto::crc32(user_bytes)
        };
        if held && remote_allowed {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataExport,
                "agent_os_llm_chat",
                0,
            );
            return -6;
        }
        // NetworkOut and agent autonomy gate the remote/export-capable path.
        // A local-only call neither leaves the device nor executes an agent
        // action, so requiring those gates made ordinary `_llm.chat()` fail
        // even when the primary Qwen model was loaded and `local-only` was
        // explicitly selected.
        if remote_allowed
            && !crate::kernel::sandbox::check_or_audit(
                crate::kernel::sandbox::Capability::NetworkOut,
                "ffi_llm_chat",
            )
        {
            return -1;
        }
        if remote_allowed && !ffi_llm_autonomy_allows() {
            return -1;
        }
        let local_allowed =
            priority.allows_local() && crate::kernel::llm_runtime::interactive_ready();
        if !remote_allowed && !local_allowed {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataExport,
                "agent_os_llm_chat",
                prompt_hash,
            );
            return -2;
        }

        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        let cap = max_tokens.min(8192) as usize;
        let now = crate::drivers::timer::Timer::new().ticks();

        let try_remote_first = remote_allowed && priority.remote_first();

        if try_remote_first {
            if let Some(n) = crate::kernel::llm_remote::infer(sys_str, user_str, cap, out) {
                if n > 0 {
                    crate::kernel::audit::audit_log(
                        u32::MAX,
                        crate::kernel::audit::AuditAction::DataExport,
                        "agent_os_llm_chat",
                        crate::kernel::audit::AuditResult::Success,
                        prompt_hash,
                    );
                    return n as i32;
                }
            }
            crate::kernel::audit::audit_log(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataExport,
                "agent_os_llm_chat",
                crate::kernel::audit::AuditResult::Failure,
                prompt_hash,
            );
            // Fall through to local fallback when local is allowed.
        }

        if local_allowed {
            if !crate::kernel::llm_engine::is_loaded()
                && crate::kernel::llm_engine::load_selected_model(now).is_err()
            {
                return -3;
            }
            // Use the loaded model's native instruct template.  Plain
            // system-newline-user text makes Qwen emit punctuation/control
            // garbage even though the NPU inference itself succeeds.
            let mut combined = crate::kernel::llm_engine::format_chat_prompt(sys_str, user_str);
            // The script's tick (`_llm.chat(..., tick)`, 2026-12-14) runs at
            // every progress step, between two tokens; a tick that raised
            // stops the answer here and the native re-raises it.
            let stopped = core::cell::Cell::new(false);
            let answered = crate::kernel::llm_engine::infer_with_progress_control(
                combined.as_str(),
                cap,
                now,
                out,
                |_| {
                    if nexusai_audio_tick_c() != 0 {
                        stopped.set(true);
                        return Err(crate::kernel::llm_engine::EngineErrorCode::Cancelled);
                    }
                    Ok(())
                },
            );
            if held {
                zeroize::Zeroize::zeroize(&mut combined);
            }
            if let Ok(n) = answered {
                return n as i32;
            }
            if stopped.get() {
                // Never hand a stopped local answer to the remote endpoint.
                return -3;
            }
        }

        // If we get here, either remote was not tried first (LocalFirst) and
        // local failed, or remote failed and there is no local fallback.
        if !try_remote_first && remote_allowed {
            if let Some(n) = crate::kernel::llm_remote::infer(sys_str, user_str, cap, out) {
                if n > 0 {
                    crate::kernel::audit::audit_log(
                        u32::MAX,
                        crate::kernel::audit::AuditAction::DataExport,
                        "agent_os_llm_chat",
                        crate::kernel::audit::AuditResult::Success,
                        prompt_hash,
                    );
                    return n as i32;
                }
            }
            crate::kernel::audit::audit_log(
                u32::MAX,
                crate::kernel::audit::AuditAction::DataExport,
                "agent_os_llm_chat",
                crate::kernel::audit::AuditResult::Failure,
                prompt_hash,
            );
        }

        -3
    }

    /// Bridge from MicroPython `_llm.set_priority(value)` to the kernel's
    /// LLM runtime routing priority.  Accepts either an integer
    /// (0/1/2/3 = RemoteFirst / LocalFirst / RemoteOnly / LocalOnly)
    /// or a string ("remote-first" etc.) — the FFI takes the integer
    /// form; the C wrapper handles string→int conversion.
    ///
    /// Returns:
    ///   0  — success
    ///   -1 — value out of range (not 0..=3)
    ///   -2 — runtime not yet initialised (boot timing)
    ///   -5 — sandbox RbacChange capability denied
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_llm_set_priority(value: u32) -> i32 {
        if value > 3 {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::RbacChange,
            "ffi_llm_set_priority",
        ) {
            return -5;
        }
        let priority = crate::kernel::llm_runtime::Priority::from_raw(value as u8);
        let now = crate::drivers::timer::Timer::new().ticks();
        if crate::kernel::llm_runtime::set_priority(priority, now) {
            0
        } else {
            -2
        }
    }

    /// Bridge from MicroPython `_llm.set_host(host, [ip])` to the kernel's
    /// remote LLM config store.  Lets a Python admin script repoint the
    /// remote endpoint at a different Azure region, staging host, or
    /// private VNET IP without re-entering the API key.
    ///
    /// Returns:
    ///   0  — success
    ///   -1 — invalid pointer / utf-8
    ///   -2 — invalid host (failed validate_hostname)
    ///   -3 — invalid IP literal (when ip_len > 0)
    ///   -4 — config missing (run `llm remote configure ...` first)
    ///   -5 — sandbox capability denied (RbacChange required — changing
    ///        the remote endpoint redirects PHI-bearing traffic, so
    ///        gating at admin level matches the threat model)
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_llm_set_host(
        host_ptr: *const u8,
        host_len: u32,
        ip_ptr: *const u8,
        ip_len: u32,
    ) -> i32 {
        if host_ptr.is_null() || host_len == 0 {
            return -1;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::RbacChange,
            "ffi_llm_set_host",
        ) {
            return -5;
        }
        let host_bytes = slice::from_raw_parts(host_ptr, host_len as usize);
        let host_str = match core::str::from_utf8(host_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let ip_opt: Option<&str> = if ip_ptr.is_null() || ip_len == 0 {
            None
        } else {
            let ip_bytes = slice::from_raw_parts(ip_ptr, ip_len as usize);
            match core::str::from_utf8(ip_bytes) {
                Ok(s) if !s.is_empty() => Some(s),
                Ok(_) => None,
                Err(_) => return -1,
            }
        };
        match crate::kernel::llm_remote::set_host(host_str, ip_opt) {
            Ok(_) => 0,
            Err(reason) => match reason {
                "invalid-host" => -2,
                "invalid-host-ip" => -3,
                "config-missing-or-disabled" => -4,
                _ => -1,
            },
        }
    }

    /// Bridge from MicroPython `_llm.vision_chat(system, user, image, mime,
    /// max_tokens)` to the kernel's configured remote vision LLM
    /// (GPT-4o / GPT-4 Turbo Vision / GPT-5 multimodal).
    ///
    /// Returns:
    ///   >= 0 — bytes written into out_buf
    ///   -1   — invalid pointer / utf-8 / out_buf too small
    ///   -2   — remote not configured or not allowed by priority
    ///   -3   — vision call failed (see audit log + structured stage)
    ///   -4   — image rejected: empty, too large, or unsupported MIME
    ///   -5   — sandbox capability denied (NetworkOut required) or agent
    ///          autonomy below Staged
    ///
    /// Unlike `nexusai_llm_chat` there is no local fallback — local
    /// vision is MedGemma and is exposed via the `_medimg` module
    /// directly.  Vision routing always goes remote when called via
    /// this FFI.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_llm_vision_chat(
        sys_ptr: *const u8,
        sys_len: u32,
        user_ptr: *const u8,
        user_len: u32,
        image_ptr: *const u8,
        image_len: u32,
        mime_ptr: *const u8,
        mime_len: u32,
        max_tokens: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if sys_ptr.is_null()
            || user_ptr.is_null()
            || image_ptr.is_null()
            || mime_ptr.is_null()
            || out_buf.is_null()
            || out_buf_len == 0
            || image_len == 0
        {
            return -1;
        }
        // An app that was given patient records (2026-12-24).
        if crate::kernel::llm_engine::records_held() || crate::kernel::private_line::active() {
            return -6;
        }
        if !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::NetworkOut,
            "ffi_llm_vision_chat",
        ) {
            return -5;
        }
        // Second gate (2026-09-11): scripts may only reach the LLM while
        // agent autonomy is Staged or Full.
        if !ffi_llm_autonomy_allows() {
            return -5;
        }
        let sys_bytes = slice::from_raw_parts(sys_ptr, sys_len as usize);
        let user_bytes = slice::from_raw_parts(user_ptr, user_len as usize);
        let image_bytes = slice::from_raw_parts(image_ptr, image_len as usize);
        let mime_bytes = slice::from_raw_parts(mime_ptr, mime_len as usize);
        let sys_str = match core::str::from_utf8(sys_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let user_str = match core::str::from_utf8(user_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        let mime_str = match core::str::from_utf8(mime_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };

        let priority = crate::kernel::llm_runtime::priority();
        let remote_allowed =
            priority.allows_remote() && crate::kernel::llm_remote::is_configured_cached();
        if !remote_allowed {
            return -2;
        }

        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        let cap = max_tokens.min(8192) as usize;
        match crate::kernel::llm_remote::infer_vision_diag(
            sys_str,
            user_str,
            image_bytes,
            mime_str,
            cap,
            out,
        ) {
            Ok(n) => n as i32,
            Err(stage) => {
                // Distinguish image-validation failures from runtime/network
                // failures so the Python caller can give a clearer error.
                if matches!(
                    stage,
                    "image-empty" | "image-too-large" | "image-mime-unsupported"
                ) {
                    -4
                } else {
                    -3
                }
            }
        }
    }

    // ── OMOP CDM v5.4 (clinical analytics) ────────────────────────────────
    //
    // Lets MicroPython scripts produce OMOP-formatted clinical rows
    // directly from FHIR-style inputs.  Composes with `_camera`,
    // `_medimg`, and `_llm.vision_chat` for clinical workflows that
    // also need a structured analytics export.  All three exposed
    // functions return JSON strings ready for JSONL append; the
    // Python wrapper writes them to disk via standard file IO.
    //
    // No capability gate here — these functions are pure JSON
    // serialisation with no network or PHI-store interaction.  The
    // bytes the script puts INTO the OMOP row determine PHI status;
    // the row builder itself doesn't add or remove anything.

    /// Look up an OMOP gender concept_id from a FHIR-style code.
    /// Accepts `"male"` / `"female"` / anything else (returns UNKNOWN).
    /// Returns 0 on invalid pointer/UTF-8 (also OMOP UNKNOWN).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_gender_concept_id(
        code_ptr: *const u8,
        code_len: u32,
    ) -> i64 {
        if code_ptr.is_null() {
            return crate::kernel::omop::gender::UNKNOWN;
        }
        let code_bytes = slice::from_raw_parts(code_ptr, code_len as usize);
        let Ok(code_str) = core::str::from_utf8(code_bytes) else {
            return crate::kernel::omop::gender::UNKNOWN;
        };
        crate::kernel::omop::fhir_gender_to_concept_id(code_str)
    }

    /// Emit the full PostgreSQL DDL for all supported OMOP tables.
    /// Returns the number of bytes written; -1 on null pointer; -2 on
    /// buffer too small.  Current output is ~8 KiB; recommended
    /// buffer size 16 KiB to leave headroom for future tables.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_ddl_all_postgres(
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if out_buf.is_null() || out_buf_len == 0 {
            return -1;
        }
        let ddl = crate::kernel::omop::ddl::all_postgres();
        let bytes = ddl.as_bytes();
        if bytes.len() > out_buf_len as usize {
            return -2;
        }
        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        out[..bytes.len()].copy_from_slice(bytes);
        bytes.len() as i32
    }

    /// Emit the PostgreSQL foreign-key constraints.  Separate from the
    /// table DDL so operators can defer FKs until after bulk-loading
    /// JSONL rows (standard OHDSI pattern).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_ddl_foreign_keys_postgres(
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if out_buf.is_null() || out_buf_len == 0 {
            return -1;
        }
        let fks = crate::kernel::omop::ddl::FOREIGN_KEYS_POSTGRES;
        let bytes = fks.as_bytes();
        if bytes.len() > out_buf_len as usize {
            return -2;
        }
        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        out[..bytes.len()].copy_from_slice(bytes);
        bytes.len() as i32
    }

    /// Look up an OMOP drug_concept_id from an RxNorm ingredient code
    /// via the bundled subset.  Returns 0 on miss or invalid input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_rxnorm_concept_id(
        rxcui_ptr: *const u8,
        rxcui_len: u32,
    ) -> i64 {
        if rxcui_ptr.is_null() {
            return 0;
        }
        let bytes = slice::from_raw_parts(rxcui_ptr, rxcui_len as usize);
        let Ok(rxcui) = core::str::from_utf8(bytes) else {
            return 0;
        };
        crate::kernel::omop::rxnorm_to_concept_id(rxcui).unwrap_or(0)
    }

    /// Build an OMOP DrugExposure JSON row from FHIR Medication inputs.
    /// `end_date_len == 0` makes end_date default to start_date (single
    /// dose).  `days_supply` < 0 surfaces as NULL.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_fhir_medication_to_drug_exposure_json(
        drug_exposure_id: i64,
        person_id: i64,
        code_ptr: *const u8,
        code_len: u32,
        code_system_ptr: *const u8,
        code_system_len: u32,
        start_date_ptr: *const u8,
        start_date_len: u32,
        end_date_ptr: *const u8,
        end_date_len: u32,
        days_supply: i32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if code_ptr.is_null()
            || code_system_ptr.is_null()
            || start_date_ptr.is_null()
            || out_buf.is_null()
            || out_buf_len == 0
        {
            return -1;
        }
        let Ok(code) = core::str::from_utf8(slice::from_raw_parts(code_ptr, code_len as usize))
        else {
            return -1;
        };
        let Ok(code_system) = core::str::from_utf8(slice::from_raw_parts(
            code_system_ptr,
            code_system_len as usize,
        )) else {
            return -1;
        };
        let Ok(start_date) = core::str::from_utf8(slice::from_raw_parts(
            start_date_ptr,
            start_date_len as usize,
        )) else {
            return -1;
        };
        let end_date = if end_date_ptr.is_null() || end_date_len == 0 {
            None
        } else {
            match core::str::from_utf8(slice::from_raw_parts(end_date_ptr, end_date_len as usize)) {
                Ok(s) => Some(s),
                Err(_) => return -1,
            }
        };
        let days = if days_supply < 0 {
            None
        } else {
            Some(days_supply)
        };
        let d = crate::kernel::omop::fhir_medication_to_drug_exposure(
            drug_exposure_id,
            person_id,
            code,
            code_system,
            start_date,
            end_date,
            days,
        );
        let json = d.to_json();
        let bytes = json.as_bytes();
        if bytes.len() > out_buf_len as usize {
            return -2;
        }
        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        out[..bytes.len()].copy_from_slice(bytes);
        bytes.len() as i32
    }

    /// Look up an OMOP condition_concept_id from an ICD-10-CM code via
    /// the bundled subset.  Returns 0 on miss or invalid input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_icd10cm_concept_id(
        code_ptr: *const u8,
        code_len: u32,
    ) -> i64 {
        if code_ptr.is_null() {
            return 0;
        }
        let bytes = slice::from_raw_parts(code_ptr, code_len as usize);
        let Ok(code) = core::str::from_utf8(bytes) else {
            return 0;
        };
        crate::kernel::omop::icd10cm_to_concept_id(code).unwrap_or(0)
    }

    /// Look up an OMOP condition_concept_id from a SNOMED-CT code via
    /// the bundled subset.  Returns 0 on miss or invalid input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_snomed_condition_concept_id(
        code_ptr: *const u8,
        code_len: u32,
    ) -> i64 {
        if code_ptr.is_null() {
            return 0;
        }
        let bytes = slice::from_raw_parts(code_ptr, code_len as usize);
        let Ok(code) = core::str::from_utf8(bytes) else {
            return 0;
        };
        crate::kernel::omop::snomed_condition_to_concept_id(code).unwrap_or(0)
    }

    /// Build an OMOP ConditionOccurrence JSON row from FHIR Condition
    /// inputs.  Resolves concept_id via the bundled SNOMED + ICD-10-CM
    /// subsets; codes outside the subset surface in
    /// condition_source_value for downstream Athena resolution.
    /// `end_date_len == 0` produces a NULL condition_end_date.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_fhir_condition_to_condition_occurrence_json(
        condition_occurrence_id: i64,
        person_id: i64,
        code_ptr: *const u8,
        code_len: u32,
        code_system_ptr: *const u8,
        code_system_len: u32,
        start_date_ptr: *const u8,
        start_date_len: u32,
        end_date_ptr: *const u8,
        end_date_len: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if code_ptr.is_null()
            || code_system_ptr.is_null()
            || start_date_ptr.is_null()
            || out_buf.is_null()
            || out_buf_len == 0
        {
            return -1;
        }
        let Ok(code) = core::str::from_utf8(slice::from_raw_parts(code_ptr, code_len as usize))
        else {
            return -1;
        };
        let Ok(code_system) = core::str::from_utf8(slice::from_raw_parts(
            code_system_ptr,
            code_system_len as usize,
        )) else {
            return -1;
        };
        let Ok(start_date) = core::str::from_utf8(slice::from_raw_parts(
            start_date_ptr,
            start_date_len as usize,
        )) else {
            return -1;
        };
        let end_date = if end_date_ptr.is_null() || end_date_len == 0 {
            None
        } else {
            match core::str::from_utf8(slice::from_raw_parts(end_date_ptr, end_date_len as usize)) {
                Ok(s) => Some(s),
                Err(_) => return -1,
            }
        };
        let c = crate::kernel::omop::fhir_condition_to_condition_occurrence(
            condition_occurrence_id,
            person_id,
            code,
            code_system,
            start_date,
            end_date,
        );
        let json = c.to_json();
        let bytes = json.as_bytes();
        if bytes.len() > out_buf_len as usize {
            return -2;
        }
        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        out[..bytes.len()].copy_from_slice(bytes);
        bytes.len() as i32
    }

    /// Look up an OMOP measurement_concept_id from a LOINC code via the
    /// bundled subset.  Returns 0 (unmapped) on miss or invalid input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_loinc_concept_id(
        code_ptr: *const u8,
        code_len: u32,
    ) -> i64 {
        if code_ptr.is_null() {
            return 0;
        }
        let bytes = slice::from_raw_parts(code_ptr, code_len as usize);
        let Ok(code) = core::str::from_utf8(bytes) else {
            return 0;
        };
        crate::kernel::omop::loinc_to_concept_id(code).unwrap_or(0)
    }

    /// Look up an OMOP unit_concept_id from a unit string via the
    /// bundled subset.  Returns 0 (unmapped) on miss or invalid input.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_unit_concept_id(
        unit_ptr: *const u8,
        unit_len: u32,
    ) -> i64 {
        if unit_ptr.is_null() {
            return 0;
        }
        let bytes = slice::from_raw_parts(unit_ptr, unit_len as usize);
        let Ok(unit) = core::str::from_utf8(bytes) else {
            return 0;
        };
        crate::kernel::omop::unit_string_to_concept_id(unit).unwrap_or(0)
    }

    /// Build an OMOP Person JSON row from FHIR Patient inputs.
    /// Returns the number of bytes written to `out_buf`, -1 on
    /// invalid input, -2 on buffer too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_fhir_patient_to_person_json(
        person_id: i64,
        fhir_id_ptr: *const u8,
        fhir_id_len: u32,
        gender_ptr: *const u8,
        gender_len: u32,
        year_of_birth: i32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if fhir_id_ptr.is_null() || gender_ptr.is_null() || out_buf.is_null() || out_buf_len == 0 {
            return -1;
        }
        let fhir_id_bytes = slice::from_raw_parts(fhir_id_ptr, fhir_id_len as usize);
        let gender_bytes = slice::from_raw_parts(gender_ptr, gender_len as usize);
        let Ok(fhir_id) = core::str::from_utf8(fhir_id_bytes) else {
            return -1;
        };
        let Ok(gender) = core::str::from_utf8(gender_bytes) else {
            return -1;
        };
        let person =
            crate::kernel::omop::fhir_patient_to_person(person_id, fhir_id, gender, year_of_birth);
        let json = person.to_json();
        let bytes = json.as_bytes();
        if bytes.len() > out_buf_len as usize {
            return -2;
        }
        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        out[..bytes.len()].copy_from_slice(bytes);
        bytes.len() as i32
    }

    /// Build an OMOP Measurement JSON row from FHIR Observation inputs.
    /// `value_present == 0` means the observation has no numeric value
    /// (e.g. a qualitative finding); the Measurement's `value_as_number`
    /// becomes null.  When `value_present != 0`, `value_bits` is
    /// interpreted as the f64 raw bits (caller does the bit-cast).
    /// `unit_*` may be empty to produce null `unit_source_value`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_omop_fhir_observation_to_measurement_json(
        measurement_id: i64,
        person_id: i64,
        code_ptr: *const u8,
        code_len: u32,
        code_system_ptr: *const u8,
        code_system_len: u32,
        value_present: u32,
        value_bits: u64,
        unit_ptr: *const u8,
        unit_len: u32,
        date_ptr: *const u8,
        date_len: u32,
        out_buf: *mut u8,
        out_buf_len: u32,
    ) -> i32 {
        if code_ptr.is_null()
            || code_system_ptr.is_null()
            || date_ptr.is_null()
            || out_buf.is_null()
            || out_buf_len == 0
        {
            return -1;
        }
        let Ok(code) = core::str::from_utf8(slice::from_raw_parts(code_ptr, code_len as usize))
        else {
            return -1;
        };
        let Ok(code_system) = core::str::from_utf8(slice::from_raw_parts(
            code_system_ptr,
            code_system_len as usize,
        )) else {
            return -1;
        };
        let Ok(date) = core::str::from_utf8(slice::from_raw_parts(date_ptr, date_len as usize))
        else {
            return -1;
        };
        let unit = if unit_ptr.is_null() || unit_len == 0 {
            ""
        } else {
            match core::str::from_utf8(slice::from_raw_parts(unit_ptr, unit_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            }
        };
        let value = if value_present == 0 {
            None
        } else {
            Some(f64::from_bits(value_bits))
        };
        let m = crate::kernel::omop::fhir_observation_to_measurement(
            measurement_id,
            person_id,
            code,
            code_system,
            value,
            unit,
            date,
        );
        let json = m.to_json();
        let bytes = json.as_bytes();
        if bytes.len() > out_buf_len as usize {
            return -2;
        }
        let out = slice::from_raw_parts_mut(out_buf, out_buf_len as usize);
        out[..bytes.len()].copy_from_slice(bytes);
        bytes.len() as i32
    }

    // ── Peer-pin registry (admin) ──────────────────────────────────────────
    //
    // FFI surface for populating `auth::peer_pin::PEER_PIN_REGISTRY` from
    // a Python admin shell.  All three entry points require the calling
    // Python sandbox session to hold `Permission::ManageUsers` (which is
    // Admin-only by default per `rbac::PermissionMatrix`).  Operators run
    // these from a startup script (typically off a signed config file)
    // to bind operator certificates / SSH keys to user_ids before any
    // network handshake reaches the dispatch path.
    //
    // Kind values (must match `auth::peer_pin::PeerPinKind`):
    //   1 = TlsCert   (SHA-256 of mTLS client leaf-cert DER)
    //   2 = SshEd25519 (SHA-256 of SSH peer Ed25519 raw pubkey bytes)

    /// Internal: confirm the active sandbox session has Admin authority
    /// (`Permission::ManageUsers`).  Returns the authenticated user_id on
    /// success, `None` (and audit-logs the denial) on failure.
    fn require_manage_users(resource: &'static str) -> Option<u32> {
        let user_id = SANDBOX_ACTIVE_USER_ID.load(Ordering::Acquire);
        if user_id == u32::MAX {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                resource,
                0,
            );
            return None;
        }
        let allowed = crate::kernel::rbac::with_user_registry(|reg| {
            reg.has_permission(user_id, crate::kernel::rbac::Permission::ManageUsers)
        });
        if !allowed {
            crate::kernel::refusal_svc::refused(
                user_id,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                resource,
                0,
            );
            return None;
        }
        Some(user_id)
    }

    /// Decode a `kind: u32` argument into `PeerPinKind`.  Returns `None`
    /// for unrecognised values; the caller surfaces this as `-1`.
    fn decode_pin_kind(kind: u32) -> Option<crate::kernel::auth::peer_pin::PeerPinKind> {
        match kind {
            1 => Some(crate::kernel::auth::peer_pin::PeerPinKind::TlsCert),
            2 => Some(crate::kernel::auth::peer_pin::PeerPinKind::SshEd25519),
            _ => None,
        }
    }

    /// Install a peer-pin → user_id mapping.  Admin-only.
    ///
    /// Returns:
    ///   *  0 on success.
    ///   * -1 on bad input (null/short hash, unknown kind, user_id 0).
    ///   * -2 on capability denial (not authenticated as Admin).
    ///   * -3 on `DegeneratePin` (hash collides with a binding sentinel).
    ///   * -4 on `DuplicatePin` (kind+hash already registered).
    ///   * -5 on `RegistryFull`.
    ///   * -6 on internal/RNG/other failure.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_peer_pin_install(
        kind: u32,
        hash_ptr: *const u8,
        hash_len: u32,
        target_user_id: u32,
    ) -> i32 {
        if hash_ptr.is_null() || hash_len != 32 || target_user_id == 0 {
            return -1;
        }
        let kind = match decode_pin_kind(kind) {
            Some(k) => k,
            None => return -1,
        };
        let admin_uid = match require_manage_users("peer_pin_install_denied") {
            Some(u) => u,
            None => return -2,
        };
        let hash_slice = core::slice::from_raw_parts(hash_ptr, 32);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(hash_slice);
        let result =
            crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY.install(kind, hash, target_user_id);
        let (rc, audit_result) = match result {
            Ok(()) => (0, crate::kernel::audit::AuditResult::Success),
            Err(crate::kernel::auth::peer_pin::PinError::DegeneratePin) => {
                (-3, crate::kernel::audit::AuditResult::Denied)
            }
            Err(crate::kernel::auth::peer_pin::PinError::DuplicatePin) => {
                (-4, crate::kernel::audit::AuditResult::Denied)
            }
            Err(crate::kernel::auth::peer_pin::PinError::RegistryFull) => {
                (-5, crate::kernel::audit::AuditResult::Failure)
            }
            Err(crate::kernel::auth::peer_pin::PinError::InvalidUserId) => {
                (-1, crate::kernel::audit::AuditResult::Denied)
            }
        };
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "peer_pin_install",
            audit_result,
            target_user_id,
        );
        rc
    }

    /// Revoke a peer-pin → user_id mapping.  Admin-only.
    ///
    /// Returns 1 if a mapping was removed, 0 if none was found, -1 on bad
    /// input, -2 on capability denial.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_peer_pin_revoke(
        kind: u32,
        hash_ptr: *const u8,
        hash_len: u32,
    ) -> i32 {
        if hash_ptr.is_null() || hash_len != 32 {
            return -1;
        }
        let kind = match decode_pin_kind(kind) {
            Some(k) => k,
            None => return -1,
        };
        let admin_uid = match require_manage_users("peer_pin_revoke_denied") {
            Some(u) => u,
            None => return -2,
        };
        let hash_slice = core::slice::from_raw_parts(hash_ptr, 32);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(hash_slice);
        let removed = crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY.revoke(kind, &hash);
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "peer_pin_revoke",
            if removed {
                crate::kernel::audit::AuditResult::Success
            } else {
                crate::kernel::audit::AuditResult::Failure
            },
            0,
        );
        if removed {
            1
        } else {
            0
        }
    }

    /// Look up the user_id bound to `(kind, hash)`.  Admin-only.
    ///
    /// Returns the user_id (always > 0 for a registered mapping) on hit, 0
    /// on miss, -1 on bad input, -2 on capability denial.
    ///
    /// Returning the user_id directly is intentional: lookup is itself
    /// privileged (registry membership reveals which certs/keys correspond
    /// to which operators) and the only callers are admin tooling.  Lower
    /// privilege paths (network dispatch) use the in-kernel `lookup`
    /// function directly via `mint_session_for_peer`, never via FFI.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_peer_pin_lookup(
        kind: u32,
        hash_ptr: *const u8,
        hash_len: u32,
    ) -> i32 {
        if hash_ptr.is_null() || hash_len != 32 {
            return -1;
        }
        let kind = match decode_pin_kind(kind) {
            Some(k) => k,
            None => return -1,
        };
        if require_manage_users("peer_pin_lookup_denied").is_none() {
            return -2;
        }
        let hash_slice = core::slice::from_raw_parts(hash_ptr, 32);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(hash_slice);
        match crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY.lookup(kind, &hash) {
            Some(uid) => uid as i32,
            None => 0,
        }
    }

    /// Number of installed peer-pin entries.  Admin-only diagnostic.
    /// Returns the count on success, -2 on capability denial.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_peer_pin_count() -> i32 {
        if require_manage_users("peer_pin_count_denied").is_none() {
            return -2;
        }
        crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY.count() as i32
    }

    // ── HIPAA bootstrap config (admin) ─────────────────────────────────────
    //
    // The default `SecurityConfig` ships with `hipaa_mode = true` and
    // `baa_signed = false`.  Out of the box this means every HIPAA-gated
    // operation (notably `llm_remote::infer`) refuses with
    // `hipaa-not-configured` — `validate_hipaa()` rejects the missing BAA.
    // `update_config` cannot flip these bits because IT calls
    // `validate_hipaa()` first, so it is the very check we need to escape.
    //
    // Two narrow setters in `security_config` bypass that re-validation
    // and are exposed here, both gated on `Permission::ManageUsers`:
    //
    //   * `nexusai_set_baa_signed(signed)` — the operator attests that
    //     a paper Business Associate Agreement is in place.  Required
    //     before HIPAA-mode systems will route PHI to remote inference.
    //
    //   * `nexusai_set_hipaa_mode(enabled)` — for non-clinical / dev use,
    //     turn HIPAA mode off.  Outbound LLM and PHI gates relax; auditing
    //     remains on (it's separately controlled by `audit_enabled`).
    //
    // Both emit `AuditAction::ConfigChange` audit entries — the operator's
    // user_id, the new value, and the action are recorded.

    /// Set the `baa_signed` bit.  Admin-only.
    ///
    /// `signed` must be 0 (no BAA) or 1 (BAA in place).  Returns 0 on
    /// success, -1 on bad input, -2 on capability denial.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_set_baa_signed(signed: u32) -> i32 {
        if signed > 1 {
            return -1;
        }
        let admin_uid = match require_manage_users("hipaa_set_baa_denied") {
            Some(u) => u,
            None => return -2,
        };
        let new_value = signed == 1;
        crate::kernel::security_config::CONFIG_MANAGER.set_baa_signed(new_value);
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "hipaa_baa_signed",
            crate::kernel::audit::AuditResult::Success,
            new_value as u32,
        );
        0
    }

    /// Set the `hipaa_mode` bit.  Admin-only.
    ///
    /// `enabled` must be 0 (HIPAA off) or 1 (HIPAA on).  Returns 0 on
    /// success, -1 on bad input, -2 on capability denial.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_set_hipaa_mode(enabled: u32) -> i32 {
        if enabled > 1 {
            return -1;
        }
        let admin_uid = match require_manage_users("hipaa_set_mode_denied") {
            Some(u) => u,
            None => return -2,
        };
        let new_value = enabled == 1;
        crate::kernel::security_config::CONFIG_MANAGER.set_hipaa_mode(new_value);
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "hipaa_mode",
            crate::kernel::audit::AuditResult::Success,
            new_value as u32,
        );
        0
    }

    // ── Server-cert pin registry (admin) ───────────────────────────────────
    //
    // Wraps `kernel::server_pin::SERVER_PIN_REGISTRY` so admin tooling can
    // populate it from a Python startup script.  Each operation requires
    // `Permission::ManageUsers` (Admin-only) and emits a `ConfigChange`
    // audit-log entry.  Pin kind: 1 = LeafCertSha256.

    /// Install a server-cert pin for `host`.  Admin-only.
    /// Returns 0 on success, -1 on bad input, -2 on capability denial,
    /// -3 on `DegeneratePin`, -4 on `DuplicatePin`, -5 on `RegistryFull`,
    /// -6 on `InvalidHost`.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_server_pin_install(
        host_ptr: *const u8,
        host_len: u32,
        kind: u32,
        hash_ptr: *const u8,
        hash_len: u32,
    ) -> i32 {
        if host_ptr.is_null() || host_len == 0 || host_len > 253 {
            return -1;
        }
        if hash_ptr.is_null() || hash_len != 32 {
            return -1;
        }
        let kind = match crate::kernel::server_pin::decode_kind(kind) {
            Some(k) => k,
            None => return -1,
        };
        let admin_uid = match require_manage_users("server_pin_install_denied") {
            Some(u) => u,
            None => return -2,
        };
        let host_bytes = core::slice::from_raw_parts(host_ptr, host_len as usize);
        let host = match core::str::from_utf8(host_bytes) {
            Ok(s) => s,
            Err(_) => return -6,
        };
        // Plan D final review m-2 (2026-11-26): a script is never the local
        // console, so the cert check-in host's pin set cannot grow from here.
        #[cfg(feature = "cert-bundle")]
        if !crate::kernel::cert_bundle_svc::sync_pin_change_allowed(host, false) {
            return -2;
        }
        let mut hash = [0u8; 32];
        hash.copy_from_slice(core::slice::from_raw_parts(hash_ptr, 32));
        let result = crate::kernel::server_pin::SERVER_PIN_REGISTRY.install(host, kind, hash);
        let (rc, audit_result) = match result {
            Ok(()) => (0, crate::kernel::audit::AuditResult::Success),
            Err(crate::kernel::server_pin::ServerPinError::DegeneratePin) => {
                (-3, crate::kernel::audit::AuditResult::Denied)
            }
            Err(crate::kernel::server_pin::ServerPinError::DuplicatePin) => {
                (-4, crate::kernel::audit::AuditResult::Denied)
            }
            Err(crate::kernel::server_pin::ServerPinError::RegistryFull) => {
                (-5, crate::kernel::audit::AuditResult::Failure)
            }
            Err(crate::kernel::server_pin::ServerPinError::InvalidHost) => {
                (-6, crate::kernel::audit::AuditResult::Denied)
            }
        };
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "server_pin_install",
            audit_result,
            crate::kernel::crypto::crc32(host.as_bytes()),
        );
        rc
    }

    /// Revoke every pin for `(host, kind)`.  Admin-only.
    /// Returns the number of removed entries (≥ 0), -1 on bad input,
    /// -2 on capability denial.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_server_pin_revoke(
        host_ptr: *const u8,
        host_len: u32,
        kind: u32,
    ) -> i32 {
        if host_ptr.is_null() || host_len == 0 || host_len > 253 {
            return -1;
        }
        let kind = match crate::kernel::server_pin::decode_kind(kind) {
            Some(k) => k,
            None => return -1,
        };
        let admin_uid = match require_manage_users("server_pin_revoke_denied") {
            Some(u) => u,
            None => return -2,
        };
        let host_bytes = core::slice::from_raw_parts(host_ptr, host_len as usize);
        let host = match core::str::from_utf8(host_bytes) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        // Plan D final review m-2: nor can its pin be removed from a script.
        #[cfg(feature = "cert-bundle")]
        if !crate::kernel::cert_bundle_svc::sync_pin_change_allowed(host, false) {
            return -2;
        }
        let removed = crate::kernel::server_pin::SERVER_PIN_REGISTRY.revoke(host, kind);
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "server_pin_revoke",
            if removed > 0 {
                crate::kernel::audit::AuditResult::Success
            } else {
                crate::kernel::audit::AuditResult::Failure
            },
            removed as u32,
        );
        removed as i32
    }

    /// Number of installed server-pin entries.  Admin-only.
    /// Returns count, -2 on capability denial.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_server_pin_count() -> i32 {
        if require_manage_users("server_pin_count_denied").is_none() {
            return -2;
        }
        crate::kernel::server_pin::SERVER_PIN_REGISTRY.count() as i32
    }

    /// Toggle the server-pin registry's strict mode.  Admin-only.
    /// `strict==1` → unpinned hosts fail closed; `==0` → unpinned hosts
    /// pass with a permissive log entry.  Returns 0 on success, -1 on
    /// bad input, -2 on capability denial, -3 when `strict==0` is refused
    /// because HIPAA mode is on (gap review 2026-10-10, N5).
    ///
    /// At boot, strict mode is initialised from `security_config.hipaa_mode`
    /// — operators rarely need to flip it manually.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_server_pin_set_strict(strict: u32) -> i32 {
        if strict > 1 {
            return -1;
        }
        let admin_uid = match require_manage_users("server_pin_strict_denied") {
            Some(u) => u,
            None => return -2,
        };
        let on = strict == 1;
        // Refused while HIPAA mode is on (gap review 2026-10-10, N5).
        let applied = crate::kernel::server_pin::SERVER_PIN_REGISTRY
            .try_set_strict_mode(on)
            .is_ok();
        crate::kernel::audit::audit_log(
            admin_uid,
            crate::kernel::audit::AuditAction::ConfigChange,
            "server_pin_strict_mode",
            if applied {
                crate::kernel::audit::AuditResult::Success
            } else {
                crate::kernel::audit::AuditResult::Denied
            },
            on as u32,
        );
        if applied {
            0
        } else {
            -3
        }
    }

    /// Diagnostic: snapshot the HIPAA-relevant bits.
    /// Returns a packed integer:
    ///   bit 0 — hipaa_mode
    ///   bit 1 — baa_signed
    ///   bit 2 — audit_enabled
    ///   bit 3 — encryption_at_rest
    ///   bit 4 — tls_enabled
    ///   bit 5 — validate_hipaa() returns Ok
    /// No capability gate — read-only diagnostic suitable for boot-time
    /// status displays.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_hipaa_status() -> u32 {
        let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
        let mut bits: u32 = 0;
        if cfg.hipaa_mode {
            bits |= 1 << 0;
        }
        if cfg.baa_signed {
            bits |= 1 << 1;
        }
        if cfg.audit_enabled {
            bits |= 1 << 2;
        }
        if cfg.encryption_at_rest {
            bits |= 1 << 3;
        }
        if cfg.tls_enabled {
            bits |= 1 << 4;
        }
        if cfg.validate_hipaa().is_ok() {
            bits |= 1 << 5;
        }
        bits
    }

    /// Fill an 11-slot u64 array with the live RAM + CPU report (consumed by the
    /// `_resource` MicroPython module). Order:
    /// [total, used, free, available, committed, largest_contig, pressure_pct,
    ///  headroom, cpu_now_pct, cpu_forecast_pct, cpu_slope_micro(i64 bits)].
    /// # Safety: `out` must point to at least 11 writable u64 slots.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_resource_report(out: *mut u64) {
        if out.is_null() {
            return;
        }
        let r = crate::kernel::resource::report();
        let cf = crate::kernel::resource::cpu_forecast();
        let vals = [
            r.total,
            r.used,
            r.free,
            r.available,
            r.committed,
            r.largest_contig,
            r.pressure_pct as u64,
            r.headroom,
            cf.now_pct as u64,
            cf.forecast_pct as u64,
            cf.slope_micro as u64, // i64 bit-reinterpreted; consumer treats as signed
        ];
        for (i, v) in vals.iter().enumerate() {
            core::ptr::write(out.add(i), *v);
        }
    }

    /// 1 if an allocation of `bytes` would currently be admitted, else 0.
    /// Non-reserving probe for agent pre-flight. # Safety: pure read, no ptr args.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_resource_would_admit(bytes: u64) -> u32 {
        if crate::kernel::resource::would_admit(bytes) {
            1
        } else {
            0
        }
    }

    /// 1 if an automated launch of `kind` would currently be admitted by the
    /// CPU-exhaustion forecast, else 0. kind: 0=AgentJob 1=GuiApp 2=ModelLoad
    /// 3=Pip 4+=Worker. Non-reserving; for agent pre-flight (`_resource.can_launch`).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_resource_would_admit_cpu(kind: u32) -> u32 {
        use crate::kernel::resource::LaunchKind;
        let k = match kind {
            0 => LaunchKind::AgentJob,
            1 => LaunchKind::GuiApp,
            2 => LaunchKind::ModelLoad,
            3 => LaunchKind::Pip,
            _ => LaunchKind::Worker,
        };
        if crate::kernel::resource::would_admit_cpu(k) {
            1
        } else {
            0
        }
    }

    // ── agent_skills FFI ───────────────────────────────────────────────────────
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skill_add(
        name_ptr: *const u8,
        name_len: u32,
        content_ptr: *const u8,
        content_len: u32,
    ) -> i32 {
        let name =
            match core::str::from_utf8(core::slice::from_raw_parts(name_ptr, name_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        let content = match core::str::from_utf8(core::slice::from_raw_parts(
            content_ptr,
            content_len as usize,
        )) {
            Ok(s) => s,
            Err(_) => return -1,
        };
        match crate::kernel::agent_skills::skill_add(name, content) {
            Ok(()) => 0,
            Err(_) => -2,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skill_get(
        name_ptr: *const u8,
        name_len: u32,
        out_ptr: *mut u8,
        out_cap: u32,
        out_len: *mut u32,
    ) -> i32 {
        let name =
            match core::str::from_utf8(core::slice::from_raw_parts(name_ptr, name_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        let out = core::slice::from_raw_parts_mut(out_ptr, out_cap as usize);
        match crate::kernel::agent_skills::skill_get(name, out) {
            Ok(n) => {
                *out_len = n as u32;
                0
            }
            Err(_) => -2,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skill_list(
        out_ptr: *mut u8,
        out_cap: u32,
        out_len: *mut u32,
    ) -> i32 {
        let out = core::slice::from_raw_parts_mut(out_ptr, out_cap as usize);
        match crate::kernel::agent_skills::skill_list(out) {
            Ok(n) => {
                *out_len = n as u32;
                0
            }
            Err(_) => -2,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skill_remove(name_ptr: *const u8, name_len: u32) -> i32 {
        let name =
            match core::str::from_utf8(core::slice::from_raw_parts(name_ptr, name_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        match crate::kernel::agent_skills::skill_remove(name) {
            Ok(()) => 0,
            Err(_) => -2,
        }
    }

    // ── agent_genesis FFI ──────────────────────────────────────────────────────
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_genesis_env_create(
        name_ptr: *const u8,
        name_len: u32,
        desc_ptr: *const u8,
        desc_len: u32,
    ) -> i32 {
        let name =
            match core::str::from_utf8(core::slice::from_raw_parts(name_ptr, name_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        let desc =
            match core::str::from_utf8(core::slice::from_raw_parts(desc_ptr, desc_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        match crate::kernel::agent_genesis::env_create(name, desc) {
            Ok(()) => 0,
            Err(_) => -2,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_genesis_env_list(
        out_ptr: *mut u8,
        out_cap: u32,
        out_len: *mut u32,
    ) -> i32 {
        let out = core::slice::from_raw_parts_mut(out_ptr, out_cap as usize);
        match crate::kernel::agent_genesis::env_list(out) {
            Ok(n) => {
                *out_len = n as u32;
                0
            }
            Err(_) => -2,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_genesis_env_spawn(
        env_ptr: *const u8,
        env_len: u32,
        task_ptr: *const u8,
        task_len: u32,
        out_ptr: *mut u8,
        out_cap: u32,
        out_len: *mut u32,
    ) -> i32 {
        let env_name =
            match core::str::from_utf8(core::slice::from_raw_parts(env_ptr, env_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        let task =
            match core::str::from_utf8(core::slice::from_raw_parts(task_ptr, task_len as usize)) {
                Ok(s) => s,
                Err(_) => return -1,
            };
        let out = core::slice::from_raw_parts_mut(out_ptr, out_cap as usize);
        match crate::kernel::agent_genesis::env_spawn(env_name, task, out) {
            Ok(n) => {
                *out_len = n as u32;
                0
            }
            Err(_) => -2,
        }
    }

    // ── _graph module bridge ────────────────────────────────────────────
    // 16 live graphs max; slots are reused after free.  Rebuild-not-
    // mutate (Csr is immutable), so the bridge is 5 calls: build / topo /
    // bfs / shortest_path / free.  All outputs are written into caller
    // buffers as u32 arrays; rc<0 = error, rc>=0 = element count. Each
    // slot pairs the frozen CSR with the byte count reserved for it
    // against the sandbox memory quota, released on `free` (or on any
    // error path taken after a successful reserve).
    const GRAPH_HANDLES: usize = 16;
    // Algorithms (topo/bfs/dijkstra) run to completion while holding this
    // lock — fine today since the sandbox executes scripts single-threaded
    // per core; revisit (e.g. clone-out-of-lock) if graph ops ever run
    // concurrently with other lock holders on a multi-core dispatch path.
    static GRAPH_TABLE: spin::Mutex<[Option<(crate::kernel::graph::Csr, usize)>; GRAPH_HANDLES]> =
        spin::Mutex::new([const { None }; GRAPH_HANDLES]);

    /// rc: >=0 handle; -1 table full; -2 bad edge/node; -3 over limits or
    /// sandbox quota refused.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_build(
        node_count: u32,
        edges: *const u32, // triples (u,v,w), edge_count*3 u32s
        edge_count: u32,
    ) -> i32 {
        let mut builder = crate::kernel::graph::GraphBuilder::new(node_count);
        for i in 0..edge_count as usize {
            let u = *edges.add(i * 3);
            let v = *edges.add(i * 3 + 1);
            let w = *edges.add(i * 3 + 2);
            if builder.add_edge(u, v, w).is_err() {
                return -2;
            }
        }
        let reserve_bytes = (node_count as usize + 1 + 2 * edge_count as usize) * 4;
        if !sandbox_try_reserve_memory(reserve_bytes) {
            return -3;
        }
        let csr = match builder.freeze(crate::kernel::graph::GraphLimits::DEFAULT) {
            Ok(csr) => csr,
            Err(_) => {
                sandbox_release_memory(reserve_bytes);
                return -3;
            }
        };
        let mut table = GRAPH_TABLE.lock();
        for (slot, entry) in table.iter_mut().enumerate() {
            if entry.is_none() {
                *entry = Some((csr, reserve_bytes));
                return slot as i32;
            }
        }
        sandbox_release_memory(reserve_bytes);
        -1
    }

    /// rc: node count written to `out`; -1 bad handle; -4 cycle (cycle
    /// witness written to out[0]); -5 out buffer too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_topo(handle: i32, out: *mut u32, out_cap: u32) -> i32 {
        let table = GRAPH_TABLE.lock();
        let Some(Some((csr, _))) = table.get(handle as usize) else {
            return -1;
        };
        match csr.topo_sort() {
            Ok(order) => {
                if order.len() > out_cap as usize {
                    return -5;
                }
                for (i, node) in order.iter().enumerate() {
                    *out.add(i) = *node;
                }
                order.len() as i32
            }
            Err(crate::kernel::graph::GraphError::Cycle(witness)) => {
                if out_cap > 0 {
                    *out = witness;
                }
                -4
            }
            Err(_) => -1,
        }
    }

    /// rc: reached count written to `out`; -1 bad handle; -2 bad start;
    /// -5 out too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_bfs(
        handle: i32,
        start: u32,
        out: *mut u32,
        out_cap: u32,
    ) -> i32 {
        let table = GRAPH_TABLE.lock();
        let Some(Some((csr, _))) = table.get(handle as usize) else {
            return -1;
        };
        match csr.bfs(start) {
            Ok(res) => {
                if res.order.len() > out_cap as usize {
                    return -5;
                }
                for (i, node) in res.order.iter().enumerate() {
                    *out.add(i) = *node;
                }
                res.order.len() as i32
            }
            Err(_) => -2,
        }
    }

    /// rc: path length written to `out` (cost via *cost); 0 = target
    /// unreachable; -1 bad handle; -2 bad start or target; -5 out too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_shortest_path(
        handle: i32,
        start: u32,
        target: u32,
        cost: *mut u32,
        out: *mut u32,
        out_cap: u32,
    ) -> i32 {
        let table = GRAPH_TABLE.lock();
        let Some(Some((csr, _))) = table.get(handle as usize) else {
            return -1;
        };
        // An out-of-range target is a caller error, distinct from "no path
        // exists" (rc 0 / Python None) — `path_to` would otherwise treat it
        // as unreachable and silently return an empty path.
        if target >= csr.node_count() {
            return -2;
        }
        let sp = match csr.dijkstra(start) {
            Ok(sp) => sp,
            Err(_) => return -2,
        };
        let path = sp.path_to(target);
        if path.is_empty() {
            return 0;
        }
        if path.len() > out_cap as usize {
            return -5;
        }
        *cost = sp.dist[target as usize];
        for (i, node) in path.iter().enumerate() {
            *out.add(i) = *node;
        }
        path.len() as i32
    }

    /// rc: 0 freed; -1 bad handle.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_free(handle: i32) -> i32 {
        let mut table = GRAPH_TABLE.lock();
        match table.get_mut(handle as usize) {
            Some(entry @ Some(_)) => {
                let (_, reserved) = entry.take().unwrap();
                sandbox_release_memory(reserved);
                0
            }
            _ => -1,
        }
    }
}

// ─── Public API (MicroPython path) ───────────────────────────────────────────

#[cfg(feature = "micropython")]
pub use self::micropython_impl::*;

#[cfg(feature = "micropython")]
mod micropython_impl {
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::drivers;
    use crate::kernel::script_marks::{problem_text, ResetProblem};
    use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

    static MP_INITIALIZED: AtomicBool = AtomicBool::new(false);
    static MP_EXEC_BUSY: AtomicBool = AtomicBool::new(false);
    static FOREGROUND_GUI_ACTIVE: AtomicBool = AtomicBool::new(false);
    static BACKGROUND_GUI_POLL_ENABLED: AtomicBool = AtomicBool::new(false);
    static BACKGROUND_GUI_LAST_POLL_TICKS: AtomicU64 = AtomicU64::new(0);
    const PY_INLINE_SOURCE_MAX: usize = 512;
    /// Background-poll Python source.
    ///
    /// Previous form was `import gui as _nexusai_gui;
    /// _nexusai_gui._poll_background_apps()` — but `import gui` runs
    /// `mp_lexer_new_from_file("gui.py")` whenever the module isn't
    /// already in `sys.modules`, which lexes the full 6070-line
    /// `gui_src` blob (~750 KB).  That lex path was observed
    /// crashing MicroPython with a translation fault
    /// (`FAR=0x3860692651000408`, `EC=0x25` data abort) when the
    /// bg poll fired before any foreground script had imported
    /// `gui`, taking the kernel down with it.
    ///
    /// New form: peek `sys.modules` and call the poll function
    /// only when `gui` is genuinely already loaded.  `import sys` is
    /// tiny (always cached after first use) and never triggers the
    /// heavy `gui.py` import path, so the trap can't fire from here
    /// even if some upstream lexer bug remains.  The foreground
    /// script (or an operator explicit `gui widgets` / `gui run`)
    /// is responsible for the initial `import gui`; until that
    /// happens, the bg poll is a no-op.
    // NB: Rust string-continuation (`\` + newline + leading whitespace)
    // keeps that leading whitespace in the resulting `&str`, which is
    // disastrous for Python where indentation is syntactic.  Use
    // string concatenation instead so every line starts at column 0.
    //
    // Wrapped in try/except Exception → silent return so any subtle
    // MicroPython dict-method gap or attribute-access quirk doesn't
    // surface as `gui: background app poll failed` every tick.  The
    // poll is supplementary — when in doubt, no-op.
    const BACKGROUND_GUI_POLL_SOURCE: &str = concat!(
        "try:\n",
        "    import sys\n",
        "    _g = sys.modules.get('gui') if hasattr(sys, 'modules') else None\n",
        "    if _g is not None:\n",
        "        _step = getattr(_g, '_poll_background_apps', None)\n",
        "        if _step is not None:\n",
        "            _step()\n",
        "except Exception:\n",
        "    pass\n",
    );

    fn begin_exec() -> bool {
        begin_exec_with(crate::kernel::svc::take_next_exec_budget())
    }

    fn begin_exec_with(budget_ms: Option<u64>) -> bool {
        debug_assert!(
            !crate::kernel::svc::nested_pump_active(),
            "python: exec requested from inside a nested service-pump step"
        );
        let won = MP_EXEC_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if won {
            super::mp_ffi::reset_gui_frame_presented();
            crate::kernel::svc::script_begin(budget_ms);
        }
        won
    }

    /// GUI-exit logo restore for the Python path (2026-10-25): when a script
    /// presented at least one `_gui` frame and no background GUI app survives
    /// it, the display would otherwise keep showing the app's last frame
    /// forever after the script returns to the console.  Restore the boot
    /// logo screen instead — same behaviour as the CLI `gui` subcommands.
    /// `restore_logo_screen_after_gui_exit` dedupes against the CLI wrappers
    /// that restore explicitly (e.g. `gui widgets`), so stacked calls play
    /// the animation only once.
    ///
    /// NOT called from `poll_background_gui`: the keep-alive poll's whole
    /// point is to keep the background app's UI on screen.
    fn maybe_restore_logo_after_exec() {
        super::mp_ffi::auto_pointer_end_exec();
        if super::mp_ffi::gui_frame_presented() && !super::mp_ffi::background_gui_app_active() {
            crate::drivers::vga::restore_logo_screen_after_gui_exit();
        }
    }

    fn end_exec() -> crate::kernel::svc_policy::ScriptOutcome {
        // Tie the authenticated-session identity to the execution turn, exactly
        // as CURRENT_SCRIPT is.  Without this, a `nexusai_authenticate` performed
        // by one script would leave SANDBOX_ACTIVE_USER_ID / the session token
        // set for every LATER (lower-trust) script's PHI FFI calls — a cross-user
        // identity-persistence bug.  Clear both so each turn starts
        // unauthenticated (u32::MAX) and must re-establish identity itself.
        super::mp_ffi::sandbox_clear_active_user_id();
        super::mp_ffi::sandbox_clear_active_session_token();
        // `machine` handles are per script session (2026-11-04 hw-bus): a
        // later script must open (and be audited) again.  A running
        // background GUI app keeps the handles its launching script opened.
        if !super::mp_ffi::background_gui_app_active() {
            crate::kernel::hw_bus_ffi::close_all();
            crate::kernel::html_ffi::drop_all(); // pages of `gui.Browser`
        }
        super::bg_remote_exec_ended();
        // Detection the script started with `cv2.detect_on` (2027-01-01)
        // ends with it; a background app keeps only what it started itself.
        let _ =
            crate::kernel::img_ffi::script_detect_end(super::mp_ffi::background_gui_app_active());
        // `_gui.do_not_interrupt(True)` lasts as long as the script that set
        // it (cert-sync fix round 3, review I-A); a surviving background GUI
        // app keeps it, like the `machine` handles above.
        if !super::mp_ffi::background_gui_app_active() {
            crate::kernel::live_content::set_do_not_interrupt(false);
            // Not after every poll of a background app: each would be a first
            // refusal again.  Its counts are written once a minute.
            crate::kernel::refusal_svc::end();
        }
        let outcome = crate::kernel::svc::script_end();
        MP_EXEC_BUSY.store(false, Ordering::Release);
        outcome
    }

    /// Operator-visible result of an interrupted/aborted run (+ audit for
    /// budget stops, UCF SBX-001).
    fn report_script_outcome(
        uart: &mut drivers::uart::Uart,
        o: crate::kernel::svc_policy::ScriptOutcome,
    ) {
        use crate::kernel::svc_policy::StopReason;
        super::LAST_STOP.store(o.reason as u8, Ordering::Release);
        match (o.reason, o.aborted) {
            (StopReason::None, _) => return,
            (StopReason::CtrlC, false) => uart.write_line("python: interrupted (Ctrl-C)"),
            (StopReason::CtrlC, true) => uart.write_line("python: aborted (second Ctrl-C)"),
            (StopReason::Hang, _) => {
                uart.write_line("python: stopped: no sign of life (`on-hang` in app.profile)");
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::AppRun,
                    "app_hang",
                    crate::kernel::audit::AuditResult::Failure,
                    crate::kernel::app_state::hang_s().unwrap_or(0),
                );
            }
            (StopReason::Budget, aborted) => {
                let ms = o.budget_ms.unwrap_or(0);
                if aborted {
                    uart.write_line(&alloc::format!(
                        "python: aborted (budget {} ms; interrupt was not honoured)",
                        ms
                    ));
                } else {
                    uart.write_line(&alloc::format!(
                        "python: interrupted (budget {} ms exceeded)",
                        ms
                    ));
                }
                crate::kernel::logging::log_system(
                    crate::arch::aarch64::counter_value(),
                    "python-script-budget",
                    crate::kernel::logging::LogOutcome::Denied,
                    if aborted { "aborted" } else { "interrupted" },
                );
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "python_script_budget",
                    crate::kernel::audit::AuditResult::Denied,
                    ms as u32,
                );
            }
        }
        super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
    }

    /// Opaque environment handle.  MicroPython state is process-global;
    /// this struct exists so cli.rs doesn't need to change its call sites.
    pub struct PythonEnv {
        _private: (),
    }

    #[derive(Copy, Clone)]
    pub struct SandboxStatus {
        pub enabled: bool,
        pub storage_root: &'static str,
        pub memory_limit_bytes: usize,
        pub memory_used_bytes: usize,
        pub active_app_id_len: usize,
        pub active_app_id: [u8; 24],
    }

    impl PythonEnv {
        pub fn new() -> Self {
            if !MP_INITIALIZED.load(Ordering::Acquire) {
                // The interpreter's GC heap is shared by every app and must
                // not be charged to the first app's much smaller quota.
                // `python run /sandbox/<app>/...` activates that quota before
                // constructing this environment, so suspend accounting only
                // around C init and restore the exact prior state before any
                // script instruction executes.
                let sandbox_was_enabled = super::mp_ffi::sandbox_status().enabled;
                super::mp_ffi::sandbox_set_enabled(false);
                let ok = unsafe { super::mp_ffi::nexusai_micropython_init() };
                super::mp_ffi::sandbox_set_enabled(sandbox_was_enabled);
                // Only mark initialised when the C side actually built the
                // GC heap. Otherwise leave the flag false so a later call
                // (after more frames become available) can retry, and so
                // exec/exec_repl's `mp_initialized` guard reports failure
                // cleanly instead of trapping on an uninitialised heap.
                if ok != 0 {
                    MP_INITIALIZED.store(true, Ordering::Release);
                }
            }
            Self { _private: () }
        }
    }

    /// A fresh interpreter on the same memory (2026-12-24, app medical
    /// access): nothing an earlier script left - names, patched modules,
    /// `sys.modules`, callbacks, a background app, native handles - reaches
    /// the next one.  The C half and its list of statics:
    /// `nexusai_mp_restart` in `micropython_port/nexusai_mp.c`; the kernel
    /// half: `mp_ffi::drop_script_state`.
    ///
    /// `false` = no fresh interpreter: a script is running (its frames are in
    /// this memory), there is no memory, or something of an earlier script did
    /// not end in time (`drop_script_state`).  The caller must then not run
    /// anything that relies on one, and tells the operator
    /// [`last_reset_problem`].  The old heap is unreachable afterwards
    /// but not overwritten, see [`wipe_heap`].
    pub fn reset_interpreter() -> bool {
        restart(false)
    }

    /// A fresh interpreter whose earlier memory is also overwritten: for the
    /// end of a run with an identity of its own.  Not for every reset: it
    /// writes 33 MiB.
    ///
    /// Overwritten: the interpreter's whole heap and Python stack, the C
    /// result buffers, native GUI pixels, texts of NXUI windows and live
    /// drawings, video frames, `OpenVINO` inputs, the LLM prompt cache.
    /// NOT overwritten, so this is no proof that no patient data is left in
    /// RAM: the kernel stack, kernel-heap blocks already freed (the script's
    /// source, copies FFI calls made), the model's KV rows and prefix blocks
    /// of a prompt, the screen and the overlay plane's buffers.
    ///
    /// `false` = not done, or not completely; the reasons are those of
    /// [`reset_interpreter`].
    pub fn wipe_heap() -> bool {
        restart(true)
    }

    /// Why the last reset or wipe answered `false`, and what to do about it;
    /// `None` after one that worked.
    static LAST_RESET: spin::Mutex<Vec<ResetProblem>> = spin::Mutex::new(Vec::new());

    pub fn last_reset_problem() -> Option<String> {
        problem_text(&LAST_RESET.lock())
    }

    fn restart(wipe: bool) -> bool {
        let problems = restart_problems(wipe);
        // One source for the answer and its reason: never `false` without.
        let ok = problems.is_empty();
        *LAST_RESET.lock() = problems;
        ok
    }

    fn restart_problems(wipe: bool) -> Vec<ResetProblem> {
        if MP_EXEC_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return alloc::vec![ResetProblem::ScriptRunning];
        }
        // The first start takes the memory, without charging an app's quota.
        let _ = PythonEnv::new();
        let on_screen = super::mp_ffi::background_gui_app_active();
        BACKGROUND_GUI_POLL_ENABLED.store(false, Ordering::Release);
        disarm_generated_gui_autostop();
        // First the interpreter: nothing may run the old one's callbacks
        // while their handles are being closed.
        // SAFETY: the exec slot is held, so no script is on the stack; the C
        // side checks that again.
        let ready = MP_INITIALIZED.load(Ordering::Acquire)
            && unsafe {
                if wipe {
                    super::mp_ffi::nexusai_micropython_wipe() != 0
                } else {
                    super::mp_ffi::nexusai_micropython_reset() != 0
                }
            };
        MP_INITIALIZED.store(ready, Ordering::Release);
        let mut problems = super::mp_ffi::drop_script_state();
        if !ready {
            problems.push(ResetProblem::NoInterpreter);
        }
        if wipe {
            // Questions and answers of `_llm.chat`, kept for exact repeats.
            let _ = crate::kernel::llm_engine::llm_prompt_cache_clear();
        }
        MP_EXEC_BUSY.store(false, Ordering::Release);
        if on_screen {
            // The app that was closed no longer repaints its last picture.
            crate::drivers::vga::restore_logo_screen_after_gui_exit();
        }
        problems
    }

    /// `fault inject python-reset-busy` armed the probe.
    #[cfg(feature = "fault-injection")]
    static RESET_PROBE: AtomicBool = AtomicBool::new(false);

    #[cfg(feature = "fault-injection")]
    pub fn arm_reset_probe() {
        RESET_PROBE.store(true, Ordering::Release);
    }

    /// From the VM hook, so with a script on the stack: both halves of the
    /// reset must refuse.
    #[cfg(feature = "fault-injection")]
    pub(super) fn reset_probe_tick() {
        if !RESET_PROBE.load(Ordering::Relaxed) || !RESET_PROBE.swap(false, Ordering::AcqRel) {
            return;
        }
        let kernel = !reset_interpreter();
        // SAFETY: the C side refuses while a script is on the stack - that is
        // what is being tested.
        let c = kernel && unsafe { super::mp_ffi::nexusai_micropython_reset() } == 0;
        drivers::uart::Uart::new().write_line(&alloc::format!(
            "fault: python-reset-busy refused kernel={} c={}",
            u8::from(kernel),
            u8::from(c)
        ));
    }

    /// Does a background app own the screen?
    pub fn background_app_active() -> bool {
        super::mp_ffi::background_gui_app_active()
            || BACKGROUND_GUI_POLL_ENABLED.load(Ordering::Acquire)
    }

    /// Hits of `needle` in the interpreter's memory (test verb).
    #[cfg(feature = "fault-injection")]
    pub fn find_in_heap(needle: &[u8]) -> u32 {
        // SAFETY: valid pointer and length; the C side only reads.
        unsafe { super::mp_ffi::nexusai_micropython_find(needle.as_ptr(), needle.len() as u32) }
    }

    pub fn sandbox_enable(enabled: bool) {
        super::mp_ffi::sandbox_set_enabled(enabled);
    }

    pub fn sandbox_set_active_app_id(app_id: &str) -> bool {
        super::mp_ffi::sandbox_set_active_app_id(app_id)
    }

    pub fn sandbox_clear_active_app_id() {
        super::mp_ffi::sandbox_clear_active_app_id();
    }

    pub fn sandbox_set_memory_limit_bytes(bytes: usize) {
        super::mp_ffi::sandbox_set_memory_limit_bytes(bytes);
    }

    pub fn sandbox_reset_usage() {
        super::mp_ffi::sandbox_reset_usage();
    }

    pub fn sandbox_status() -> SandboxStatus {
        let status = super::mp_ffi::sandbox_status();
        SandboxStatus {
            enabled: status.enabled,
            storage_root: status.storage_root,
            memory_limit_bytes: status.memory_limit_bytes,
            memory_used_bytes: status.memory_used_bytes,
            active_app_id_len: status.active_app_id_len,
            active_app_id: status.active_app_id,
        }
    }

    fn execute_with_ffi(
        source: &str,
        uart: &mut drivers::uart::Uart,
        exec: unsafe extern "C" fn(*const u8, u32) -> i32,
    ) {
        execute_as(
            crate::kernel::sandbox::DEFAULT_SCRIPT_ID,
            source,
            uart,
            exec,
        );
    }

    /// One script from start to end under the rights of `script`.
    fn execute_as(
        script: crate::kernel::sandbox::ScriptId,
        source: &str,
        uart: &mut drivers::uart::Uart,
        exec: unsafe extern "C" fn(*const u8, u32) -> i32,
    ) {
        if !begin_exec() {
            super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
            uart.write_line("python: interpreter busy");
            return;
        }
        let mut owned_source = alloc::vec::Vec::with_capacity(source.len() + 2);
        owned_source.extend_from_slice(source.as_bytes());
        if !owned_source.ends_with(b"\n") {
            owned_source.push(b'\n');
        }
        let exec_len = owned_source.len();
        owned_source.push(0);
        crate::kernel::sandbox::set_current_script(script);
        let rc = unsafe { exec(owned_source.as_ptr(), exec_len as u32) };
        crate::kernel::sandbox::clear_current_script();
        // Medical message channels (2026-12-06): a script that ended — also
        // by an exception or Ctrl-C — leaves no reader attached on ANY
        // file-mode exec path (`python run`, wrapped single input), so a
        // held MLLP message is answered "Receiver busy" at once and no later
        // script inherits an attached channel.  REPL lines do not pass here:
        // an operator may open on one line and recv on the next.
        crate::kernel::med_chan_svc::close_all_for_script_exit();
        let outcome = end_exec();
        uart.drain_rx();
        super::PY_LAST_SCRIPT_FAILED.store(rc != 0, Ordering::Release);
        if rc != 0 {
            uart.write_line("python: script execution failed");
        }
        report_script_outcome(uart, outcome);
        maybe_restore_logo_after_exec();
    }

    fn push_python_single_quoted_literal(out: &mut alloc::string::String, source: &str) {
        const HEX: &[u8; 16] = b"0123456789abcdef";

        for ch in source.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("\\'"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f' => {
                    let value = ch as u32;
                    out.push_str("\\x");
                    out.push(HEX[((value >> 4) & 0xf) as usize] as char);
                    out.push(HEX[(value & 0xf) as usize] as char);
                }
                _ => out.push(ch),
            }
        }
    }

    pub fn execute_script(source: &str, _env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
        // File-mode execution: no auto-print of expression values.
        // Used for `python run <script>`.
        //
        // SBX-001 identity binding: the kernel-side loader sets CURRENT_SCRIPT
        // before Python entry and clears it on return.  FFI thunks read from
        // that cell — they no longer accept script_id as an argument.  Until
        // the signed-manifest installer (Wave D) issues per-script IDs, all
        // CLI-launched scripts share the canonical loader script_id 1, which
        // is registered with a default capability set on first call.
        execute_with_ffi(source, uart, super::mp_ffi::nexusai_micropython_exec);
    }

    /// The memory of an earlier signed app could not be overwritten after its
    /// run: it must be before the next one (2026-12-24).
    static WIPE_PENDING: AtomicBool = AtomicBool::new(false);

    fn wipe_after_app() -> bool {
        let done = wipe_heap();
        WIPE_PENDING.store(!done, Ordering::Release);
        done
    }

    /// Why the last reset failed, for the end of a message: without it the
    /// operator cannot tell a camera that hangs from missing memory.
    fn reset_why() -> String {
        last_reset_problem().map_or_else(String::new, |p| alloc::format!(" ({p})"))
    }

    /// An unsigned app that keeps a state (2026-12-25) also gets a fresh
    /// interpreter.  `false` = it could not be made; the app may then run, but
    /// must not get its state.
    pub fn fresh_for_state(name: &str, uart: &mut drivers::uart::Uart) -> bool {
        if super::mp_ffi::background_gui_app_active() {
            uart.write_line("app: the background app is stopped");
        }
        let fresh = if WIPE_PENDING.load(Ordering::Acquire) {
            wipe_after_app()
        } else {
            reset_interpreter()
        };
        uart.write_line(&if fresh {
            alloc::format!(
                "app: {name} starts in a fresh interpreter; variables of the Python prompt are gone"
            )
        } else {
            alloc::format!(
                "app: {name} runs without its state: no fresh interpreter could be made{}",
                reset_why()
            )
        });
        fresh
    }

    /// After that run: nothing of it is left for the next script.
    pub fn wipe_after_state(name: &str, uart: &mut drivers::uart::Uart) {
        if super::mp_ffi::background_gui_app_active() {
            uart.write_line(&alloc::format!(
                "app: {name} cannot stay in the background; it was closed"
            ));
        }
        if !wipe_after_app() {
            uart.write_line(&alloc::format!(
                "app: the memory of this run could not be overwritten{}",
                reset_why()
            ));
        }
    }

    /// `app run` (2026-12-24, UCF SBX-001).  A signed app runs alone: a fresh
    /// interpreter before it, its own rights and import rule while it runs,
    /// its memory overwritten after it.  What ends the run - the last line, an
    /// exception, Ctrl-C, the script budget - does not matter: all of them
    /// come back here from the one `exec` call.
    ///
    /// The code that runs is the text that was hashed, never the file again.
    pub fn execute_app(
        launch: crate::kernel::app_identity::Launch,
        _env: &mut PythonEnv,
        uart: &mut drivers::uart::Uart,
    ) {
        use crate::kernel::app_identity::{self, Launch};
        let Launch::Own(app, code, main) = launch else {
            // An app without a manifest is `python run`, the caller's path.
            super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
            return;
        };
        let refuse = |uart: &mut drivers::uart::Uart, why: &str| {
            super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
            uart.write_line(&alloc::format!("app: refused - {why}"));
        };
        if interpreter_busy() || app_identity::running().is_some() {
            refuse(uart, "another Python script is running");
            return;
        }
        if super::mp_ffi::background_gui_app_active() {
            uart.write_line("app: the background app is stopped");
        }
        uart.write_line(&alloc::format!(
            "app: {} starts in a fresh interpreter; variables of the Python prompt are gone",
            app.name
        ));
        let fresh = if WIPE_PENDING.load(Ordering::Acquire) {
            wipe_after_app()
        } else {
            reset_interpreter()
        };
        if !fresh {
            refuse(
                uart,
                &alloc::format!("no fresh interpreter could be made{}", reset_why()),
            );
            return;
        }
        if super::script_origin_is_agent() {
            // The reset cleared the mark on handlers of old apps; what this
            // run could leave behind would be the agent's.
            super::bg_taint_apply(crate::kernel::hw_bus_policy::BgEvent::AgentScopeEnded);
        }
        // The reset gave memory back that the app's quota had not counted.
        sandbox_reset_usage();
        let (name, script) = (app.name.clone(), app.script);
        #[cfg(feature = "medical-remote")]
        let reads = {
            use crate::kernel::sandbox::capability::Capability as C;
            app.caps.contains(C::RecordsAsk) || app.caps.contains(C::RecordsSearch)
        };
        let Some(identity) = app_identity::begin(app, code) else {
            refuse(uart, "another app is running");
            return;
        };
        execute_as(
            script,
            &crate::kernel::app_state::with_mains(&main),
            uart,
            super::mp_ffi::nexusai_micropython_exec,
        );
        drop(identity);
        #[cfg(feature = "medical-remote")]
        if reads {
            crate::kernel::med_agent_svc::app_ended();
        }
        if super::mp_ffi::background_gui_app_active() {
            uart.write_line(&alloc::format!(
                "app: {name} cannot stay in the background; it was closed"
            ));
        }
        if !wipe_after_app() {
            uart.write_line(&alloc::format!(
                "app: the memory of this run could not be overwritten{}; no signed app starts before it was",
                reset_why()
            ));
        }
    }

    pub fn execute_script_wrapped_single_input(
        source: &str,
        _env: &mut PythonEnv,
        uart: &mut drivers::uart::Uart,
    ) {
        let mut wrapped = alloc::string::String::with_capacity(source.len() + 16);
        wrapped.push_str("exec('");
        push_python_single_quoted_literal(&mut wrapped, source);
        wrapped.push_str("')");
        execute_with_ffi(
            wrapped.as_str(),
            uart,
            super::mp_ffi::nexusai_micropython_exec_single,
        );
    }

    pub fn execute_inline_command(
        source: &str,
        env: &mut PythonEnv,
        uart: &mut drivers::uart::Uart,
    ) {
        execute_repl_line(source, env, uart);
        uart.drain_rx();
    }

    /// Interactive REPL line: auto-prints expression values (is_repl=true).
    ///
    /// FIXED 2026-08-05/06 — the "wild ip in mp_execute_bytecode" kernel trap
    /// (FAR=0x3860692651000408, EC=0x25) that fired whenever a Python
    /// exception was raised while evaluating a call's arguments
    /// (`print(undefined_name)`, `print(1/0)`).
    ///
    /// Root cause (proven by chain tracing + disassembly): the compiler
    /// sank the `*_top_ptr = top->prev` chain-pop in MP_NLR_JUMP_HEAD —
    /// and the pystack restore with it — below the never-returning inline
    /// asm in nlraarch64.c's nlr_jump and deleted them as dead code (the
    /// asm had no "memory" clobber).  With the pop missing, nlr_top kept
    /// pointing at a dead VM frame's buf; the fun_bc_call re-raise
    /// (objfun.c) then longjmp'd into that dead frame, whose stack slots
    /// now held caller data — so the exception branch ran with a
    /// code_state read out of .text and faulted on the next opcode fetch.
    /// This also explains the historical "agent GUI crash" family of
    /// guard reports: every exception path leaked its buf registration.
    ///
    /// Fix: the "memory" clobber on the nlr_jump asm forces both stores to
    /// materialize before the register restore (verified in the
    /// disassembly).  Verified: NameError/ZeroDivisionError/tracebacks all
    /// print cleanly and the kernel stays up; test-agent-command-surface
    /// (previously blocked by this fault) passes.
    pub fn execute_repl_line(source: &str, _env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
        if source.len() > PY_INLINE_SOURCE_MAX {
            uart.write_line("python: inline code too large");
            return;
        }
        if !begin_exec() {
            super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
            uart.write_line("python: interpreter busy");
            return;
        }
        let mut owned_source = [0u8; PY_INLINE_SOURCE_MAX + 1];
        owned_source[..source.len()].copy_from_slice(source.as_bytes());
        crate::kernel::sandbox::set_current_script(crate::kernel::sandbox::DEFAULT_SCRIPT_ID);
        let rc = unsafe {
            super::mp_ffi::nexusai_micropython_exec_repl(owned_source.as_ptr(), source.len() as u32)
        };
        crate::kernel::sandbox::clear_current_script();
        let outcome = end_exec();
        super::PY_LAST_SCRIPT_FAILED.store(rc != 0, Ordering::Release);
        if rc == -1 {
            uart.write_line("python: runtime not initialised (GC heap alloc failed)");
        } else if rc != 0 {
            uart.write_line("python: script execution failed");
        }
        report_script_outcome(uart, outcome);
        maybe_restore_logo_after_exec();
    }

    /// Interactive REPL block: an accumulated multi-line compound statement
    /// (def/class/for/while/if/...) submitted as one unit by the console
    /// block accumulator (cli.rs + repl_block.rs, 2026-10-22).  Parsed as
    /// MP_PARSE_FILE_INPUT with is_repl=false, so bare expression lines
    /// inside the block do NOT auto-print — output comes from explicit
    /// prints, matching CPython REPL behaviour for compound statements.
    pub fn execute_repl_block(source: &str, _env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
        // 2048 = the cli.rs repl_block accumulator cap (4× CLI_MAX_LINE);
        // PY_INLINE_SOURCE_MAX (512) only fits single physical lines.
        const PY_BLOCK_SOURCE_MAX: usize = 2048;
        if source.len() > PY_BLOCK_SOURCE_MAX {
            // A rejected block is a failed submission: flag it so the
            // caller's status reporting matches the single-line path.
            super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
            uart.write_line("python: block too large");
            return;
        }
        if !begin_exec() {
            super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
            uart.write_line("python: interpreter busy");
            return;
        }
        let mut owned_source = [0u8; PY_BLOCK_SOURCE_MAX + 1];
        owned_source[..source.len()].copy_from_slice(source.as_bytes());
        crate::kernel::sandbox::set_current_script(crate::kernel::sandbox::DEFAULT_SCRIPT_ID);
        let rc = unsafe {
            super::mp_ffi::nexusai_micropython_exec_repl_block(
                owned_source.as_ptr(),
                source.len() as u32,
            )
        };
        crate::kernel::sandbox::clear_current_script();
        let outcome = end_exec();
        super::PY_LAST_SCRIPT_FAILED.store(rc != 0, Ordering::Release);
        if rc == -1 {
            uart.write_line("python: runtime not initialised (GC heap alloc failed)");
        } else if rc != 0 {
            uart.write_line("python: script execution failed");
        }
        report_script_outcome(uart, outcome);
        maybe_restore_logo_after_exec();
    }

    pub fn background_gui_supported() -> bool {
        true
    }

    pub fn interpreter_busy() -> bool {
        MP_EXEC_BUSY.load(Ordering::Acquire)
    }

    /// Arm GC-lock for the next MicroPython exec.  The agent GUI launch path
    /// calls this so gui.py's super()-heavy construction runs without the
    /// 64 KiB-threshold GC firing mid-execution and freeing the live
    /// code_state (the FAR=0x3860692651000408 / EC=0x25 mp_execute_bytecode
    /// fault).  Consumed by the next exec; auto-cleared.
    pub fn arm_gc_lock_next_exec() {
        unsafe { super::mp_ffi::nexusai_set_gc_lock_next_exec(1) };
    }

    pub fn begin_foreground_gui_session() {
        FOREGROUND_GUI_ACTIVE.store(true, Ordering::Release);
        crate::kernel::agent_control::suspend_for_foreground_gui();
    }

    // 2026-10-28 (generated-GUI autostop): generated/synthesis-launched GUI
    // apps are native `_gui` pop_key loops (or `gui.App` loops, whose
    // gui.py pop_key() wraps the same FFI) that exit only on ESC — headless
    // QEMU scenarios are serial-only and cannot deliver ESC (GUI input is
    // virtio-input/USB HID, never UART).  The QEMU suites used to recover
    // the console only because the app died on its own (the `import _fs`
    // ImportError in CONSOLE_GUI_NATIVE_TEXT_APP, removed the same day).
    // `gui autostop <ms>` (default off) sets a budget; the generated-script
    // run path in cli.rs arms a deadline per launch, and
    // nexusai_gui_pop_key returns one synthetic ESC press when the deadline
    // passes.  Operator-driven launches (`gui widgets`, hand-typed
    // `python run`) never arm it.  One-shot: self-disarms on fire and is
    // disarmed again at the end of the generated run.
    static GENERATED_GUI_AUTOSTOP_BUDGET_MS: AtomicU64 = AtomicU64::new(0);
    static GENERATED_GUI_AUTOSTOP_DEADLINE_MS: AtomicU64 = AtomicU64::new(0);

    /// Set the autostop budget (ms) for generated/synthesis-launched GUI
    /// apps; 0 disables (the default).  Takes effect on the NEXT launch.
    pub fn set_generated_gui_autostop_ms(ms: u64) {
        GENERATED_GUI_AUTOSTOP_BUDGET_MS.store(ms, Ordering::Relaxed);
        if ms == 0 {
            disarm_generated_gui_autostop();
        }
    }

    /// Current autostop budget in ms (0 = off), for `gui autostop` status.
    pub fn generated_gui_autostop_ms() -> u64 {
        GENERATED_GUI_AUTOSTOP_BUDGET_MS.load(Ordering::Relaxed)
    }

    /// Arm the deadline for one generated-script GUI run; no-op when the
    /// budget is off.
    pub fn arm_generated_gui_autostop() {
        let budget = GENERATED_GUI_AUTOSTOP_BUDGET_MS.load(Ordering::Relaxed);
        if budget > 0 {
            GENERATED_GUI_AUTOSTOP_DEADLINE_MS.store(
                crate::kernel::wallclock::monotonic_ms().saturating_add(budget),
                Ordering::Relaxed,
            );
        }
    }

    /// Drop any armed deadline (end of a generated run).
    pub fn disarm_generated_gui_autostop() {
        GENERATED_GUI_AUTOSTOP_DEADLINE_MS.store(0, Ordering::Relaxed);
    }

    /// True once when an armed deadline has passed; self-disarming, so the
    /// caller (nexusai_gui_pop_key) emits exactly one ESC press per run.
    /// No ring injection: the press is returned straight from the FFI, so
    /// KEY_STATE/repeat bookkeeping is untouched.
    pub(crate) fn generated_gui_autostop_esc_due() -> bool {
        let deadline = GENERATED_GUI_AUTOSTOP_DEADLINE_MS.load(Ordering::Relaxed);
        if deadline != 0 && crate::kernel::wallclock::monotonic_ms() >= deadline {
            GENERATED_GUI_AUTOSTOP_DEADLINE_MS.store(0, Ordering::Relaxed);
            return true;
        }
        false
    }

    pub fn end_foreground_gui_session() {
        FOREGROUND_GUI_ACTIVE.store(false, Ordering::Release);
    }

    pub fn foreground_gui_session_active() -> bool {
        FOREGROUND_GUI_ACTIVE.load(Ordering::Acquire)
    }

    pub fn enable_background_gui_polling() {
        BACKGROUND_GUI_POLL_ENABLED.store(true, Ordering::Release);
    }

    pub fn disable_background_gui_polling() {
        BACKGROUND_GUI_POLL_ENABLED.store(false, Ordering::Release);
    }

    /// Operator-controlled gate on whether the agent script-write
    /// path is allowed to call `enable_background_gui_polling()`
    /// at all.  Default OFF — the bg poll has been observed to
    /// crash MicroPython's lexer with a translation fault on
    /// the chat-generated `agent-chat.py` flow, killing the
    /// kernel.  The agent script still runs via `python run`;
    /// only the supplementary keep-alive poll is suppressed.
    ///
    ///   0 — bg poll disallowed (safe default)
    ///   1 — bg poll allowed (operator opt-in)
    static BACKGROUND_GUI_POLL_ALLOWED: AtomicU8 = AtomicU8::new(0);

    pub fn background_gui_polling_allowed() -> bool {
        BACKGROUND_GUI_POLL_ALLOWED.load(Ordering::Acquire) != 0
    }

    pub fn set_background_gui_polling_allowed(allowed: bool) {
        BACKGROUND_GUI_POLL_ALLOWED.store(if allowed { 1 } else { 0 }, Ordering::Release);
        if !allowed {
            // Also tear down any currently-enabled poll so the
            // operator's "off" toggle takes effect immediately
            // rather than only on the next script generation.
            BACKGROUND_GUI_POLL_ENABLED.store(false, Ordering::Release);
        }
    }

    /// Diagnostic: verify the GC-heap guard canaries at a labelled checkpoint.
    /// Cost is a scan of the two 64 KiB guard bands; any clobber is reported to
    /// the UART by the C side. Used to localise heap corruption around the
    /// agent `import gui` path. Remove with the C-side instrumentation.
    pub fn gc_canary_check(label: &str) {
        let mut buf = [0u8; 48];
        let n = core::cmp::min(label.len(), buf.len() - 1);
        buf[..n].copy_from_slice(&label.as_bytes()[..n]);
        // buf[n] stays 0 -> NUL-terminated for the C side.
        unsafe {
            super::mp_ffi::nexusai_gc_canary_check(buf.as_ptr());
        }
    }

    /// Like `gc_canary_check` but returns true if a guard band was clobbered.
    pub fn gc_canary_clobbered(label: &str) -> bool {
        let mut buf = [0u8; 48];
        let n = core::cmp::min(label.len(), buf.len() - 1);
        buf[..n].copy_from_slice(&label.as_bytes()[..n]);
        // buf[n] stays 0 -> NUL-terminated for the C side.
        unsafe { super::mp_ffi::nexusai_gc_canary_check(buf.as_ptr()) != 0 }
    }

    /// Read the last MicroPython exception's full rendered text (traceback +
    /// message, newlines already folded to spaces by the C side) into a
    /// caller buffer.  Returns the number of bytes written (excluding NUL).
    ///
    /// This is what the synthesis repair prompt needs: the type name alone
    /// says `NameError`, this says WHICH name and on which line.
    pub fn last_exception_text(out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let n = unsafe {
            super::mp_ffi::nexusai_micropython_last_exc_text(out.as_mut_ptr(), out.len() as u32)
        };
        (n as usize).min(out.len())
    }

    /// Read the last MicroPython exception type name into a caller buffer.
    /// Returns the number of bytes written (the name length, excluding NUL).
    pub fn last_exception_type(out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let n = unsafe {
            super::mp_ffi::nexusai_micropython_last_exc_type(out.as_mut_ptr(), out.len() as u32)
        };
        (n as usize).min(out.len())
    }

    pub fn poll_background_gui(uart: &mut drivers::uart::Uart) {
        if !BACKGROUND_GUI_POLL_ENABLED.load(Ordering::Acquire) {
            return;
        }
        let now_ticks = crate::kernel::metrics::uptime_ticks();
        let last_ticks = BACKGROUND_GUI_LAST_POLL_TICKS.load(Ordering::Acquire);
        if now_ticks == last_ticks {
            return;
        }
        BACKGROUND_GUI_LAST_POLL_TICKS.store(now_ticks, Ordering::Release);
        // Keep-alive step of a running background app: no budget, no Ctrl-C
        // (SVC final review I1 — a budget KeyboardInterrupt or a CLI Ctrl-C
        // stopped or froze the clinical app).
        if !begin_exec_with(None) {
            return;
        }
        crate::kernel::svc::script_begin_background();

        let prev_failed = super::PY_LAST_SCRIPT_FAILED.load(Ordering::Acquire);
        let rc = {
            let mut owned_source =
                alloc::vec::Vec::with_capacity(BACKGROUND_GUI_POLL_SOURCE.len() + 2);
            owned_source.extend_from_slice(BACKGROUND_GUI_POLL_SOURCE.as_bytes());
            let exec_len = owned_source.len();
            owned_source.push(0);
            crate::kernel::sandbox::set_current_script(crate::kernel::sandbox::DEFAULT_SCRIPT_ID);
            // Background-poll taint (2026-11-04 hw-bus): agent-planted or
            // agent-launched handlers stay autonomy-tier gated.
            let _origin = super::origin_scope(super::bg_taint());
            // ... and a remotely started app's stay remote-origin.
            let _remote = super::remote_origin_scope(super::bg_remote_taint());
            super::set_bg_poll_running(true);
            let rc = unsafe {
                super::mp_ffi::nexusai_micropython_exec(owned_source.as_ptr(), exec_len as u32)
            };
            super::set_bg_poll_running(false);
            crate::kernel::sandbox::clear_current_script();
            rc
        };
        let _ = end_exec();
        super::PY_LAST_SCRIPT_FAILED.store(prev_failed, Ordering::Release);

        if rc != 0 {
            BACKGROUND_GUI_POLL_ENABLED.store(false, Ordering::Release);
            uart.write_line("gui: background app poll failed");
        }
    }

    pub fn autocomplete(
        _env: &PythonEnv,
        prefix: &str,
        out_suggestions: &mut [Option<([u8; 32], usize)>; 16],
    ) -> usize {
        // A running script keeps its identity: this sets the common one and
        // clears it afterwards (2026-12-24).
        if interpreter_busy() {
            return 0;
        }
        // Use MicroPython's live-namespace autocomplete.
        // The multi-match listing is printed C-side via mp_plat_print →
        // nexusai_uart_write_bytes, which requires the AuditWrite capability
        // (SBX-001, default-deny with no active script).  Without a script
        // context the listing was silently dropped and each Tab press emitted
        // a CapabilityDeny row — grant the same default CLI-script context the
        // REPL exec path uses.
        crate::kernel::sandbox::set_current_script(crate::kernel::sandbox::DEFAULT_SCRIPT_ID);
        let mut compl_ptr: *const u8 = core::ptr::null();
        let result = unsafe {
            super::mp_ffi::nexusai_micropython_complete(
                prefix.as_ptr(),
                prefix.len() as u32,
                &mut compl_ptr,
            )
        };
        crate::kernel::sandbox::clear_current_script();
        match result {
            // -1: multiple matches, already printed to the console C-side.
            // Forward the sentinel so the CLI redraws instead of falling into
            // keyword completion (which matches nothing for prefixes like
            // "onnx." and produced a bare blank-line redraw).
            -1 => usize::MAX,
            n if n > 0 => {
                // Single common suffix of length n.
                // Build the full completed word = prefix + suffix.
                let suffix = unsafe { core::slice::from_raw_parts(compl_ptr, n as usize) };
                let p = prefix.as_bytes();
                let total = p.len() + suffix.len();
                // 32-byte cap (was 16, 2026-09-17): shim names like
                // `build_pulse_oximeter_prst` (25) were truncated.
                let mut buf = [0u8; 32];
                let capped = total.min(32);
                let p_len = p.len().min(capped);
                buf[..p_len].copy_from_slice(&p[..p_len]);
                let s_len = (capped - p_len).min(suffix.len());
                buf[p_len..p_len + s_len].copy_from_slice(&suffix[..s_len]);
                out_suggestions[0] = Some((buf, capped));
                1
            }
            _ => {
                // 0 or -1: MicroPython found no match or multiple matches
                // without reliable output. Fall back to keyword matching.
                keyword_autocomplete(prefix, out_suggestions)
            }
        }
    }

    fn keyword_autocomplete(
        prefix: &str,
        out_suggestions: &mut [Option<([u8; 32], usize)>; 16],
    ) -> usize {
        let mut count = 0usize;
        let keywords: &[&str] = &[
            "import",
            "print",
            "def",
            "if",
            "else",
            "elif",
            "for",
            "while",
            "return",
            "class",
            "try",
            "except",
            "finally",
            "with",
            "as",
            "from",
            "pass",
            "break",
            "continue",
            "lambda",
            "yield",
            "raise",
            "True",
            "False",
            "None",
            "and",
            "or",
            "not",
            "in",
            "is",
            "del",
            "global",
            "assert",
            "onnx",
            "cv2",
            "os",
            "math",
            "len",
            "range",
            "list",
            "dict",
            "str",
            "int",
            "float",
            "bool",
            "type",
            "isinstance",
            "hasattr",
            "getattr",
            "setattr",
            "input",
            "open",
            "map",
            "filter",
            "zip",
            "enumerate",
            "sorted",
            "reversed",
            "abs",
            "min",
            "max",
            "sum",
            "round",
            "hex",
            "bin",
            "oct",
            "chr",
            "ord",
            // Device-side shims (2026-09-17): complete module names even
            // before `import` lands them in the live namespace.
            "agent_os",
            "camera",
            "fhir",
            "gui",
            "nexusdoc",
            "numpy",
            "pandas",
            "wlan",
        ];
        for &kw in keywords {
            if kw.starts_with(prefix) && kw != prefix {
                if count >= 16 {
                    break;
                }
                let mut buf = [0u8; 32];
                let len = kw.len().min(32);
                buf[..len].copy_from_slice(&kw.as_bytes()[..len]);
                out_suggestions[count] = Some((buf, len));
                count += 1;
            }
        }
        count
    }

    /// Snapshot the MicroPython GC counters for the Memory Agent.
    /// Returns `(total, used, freed, max_free)` in bytes.
    /// All values are zero if the interpreter has not yet been initialised.
    pub fn gc_snapshot() -> (u64, u64, u64, u64) {
        let (mut total, mut used, mut freed, mut max_free) = (0u64, 0u64, 0u64, 0u64);
        unsafe {
            super::mp_ffi::nexusai_gc_info(&mut total, &mut used, &mut freed, &mut max_free);
        }
        (total, used, freed, max_free)
    }
}

// ─── Built-in interpreter path (default, no feature flag) ────────────────────

#[cfg(not(feature = "micropython"))]
use crate::drivers;
#[cfg(not(feature = "micropython"))]
use alloc::collections::BTreeMap;
#[cfg(not(feature = "micropython"))]
use alloc::format;
#[cfg(not(feature = "micropython"))]
use alloc::string::{String, ToString};
#[cfg(not(feature = "micropython"))]
use alloc::vec::Vec;

// Recursion limit
#[cfg(not(feature = "micropython"))]
pub const RECURSION_LIMIT: usize = 32;

#[cfg(not(feature = "micropython"))]
#[derive(Clone, Debug, PartialEq)]
pub enum PyValue {
    None,
    /// Python `True` / `False`.  Distinct from `Int` so `type(x)` and
    /// `isinstance(x, bool)` round-trip — though Python itself treats `bool`
    /// as a subclass of `int`, so arithmetic on `Bool` upcasts to `Int`.
    Bool(bool),
    Int(i32),
    Float(f32),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<PyValue>),
    /// Python tuple `(a, b, c)`.  Immutable in spirit (we don't enforce it
    /// here — the interpreter has no in-place tuple mutation operator).
    Tuple(Vec<PyValue>),
    /// Python dict.  Stored as a `Vec<(k, v)>` rather than `BTreeMap` because
    /// `PyValue` is not `Ord` (`Float` is only partially ordered).  Lookup is
    /// linear; for the script-runner workloads this interpreter sees that's
    /// well within budget.
    Dict(Vec<(PyValue, PyValue)>),
    UserFunc(String),
    /// `__import__('foo')` result — a marker carrying the module name.
    /// Attribute access on this falls through to the existing module-alias
    /// dispatch (`np.zeros(...)` etc).  No real submodule support.
    Module(String),
    /// Class-instance value.  `attrs` carries instance state set inside
    /// `__init__` and via `self.x = ...` assignments.  Method lookup falls
    /// through to the corresponding `ClassDef` in `env.classes`, which
    /// also holds shared class-level attributes and the optional parent
    /// class name for `super()` lookups.
    Instance {
        class_name: String,
        attrs: Vec<(String, PyValue)>,
    },
    /// Mutable iterator state — `iter(x)` materialisation that `next(x)`
    /// can advance.  `RefCell` provides interior mutability so the same
    /// `PyValue` clone can be passed by value through `eval_expr` returns
    /// while the position state is shared.  When `pos >= items.len()`,
    /// `next` raises `StopIteration` (or returns the default arg).
    Iter(alloc::rc::Rc<core::cell::RefCell<IterState>>),
}

#[cfg(not(feature = "micropython"))]
#[derive(Clone, Debug, PartialEq)]
pub struct IterState {
    pub items: Vec<PyValue>,
    pub pos: usize,
}

#[cfg(not(feature = "micropython"))]
impl PyValue {
    pub fn as_int(&self) -> Option<i32> {
        match self {
            PyValue::Int(i) => Some(*i),
            PyValue::Bool(b) => Some(i32::from(*b)),
            PyValue::Float(f) => Some(*f as i32),
            PyValue::Str(s) => s.trim().parse::<i32>().ok(),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f32> {
        match self {
            PyValue::Float(f) => Some(*f),
            PyValue::Int(i) => Some(*i as f32),
            PyValue::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            PyValue::Str(s) => s.trim().parse::<f32>().ok(),
            _ => None,
        }
    }

    /// Python's truthiness rules — see `bool(x)` / `if x:` semantics.
    /// Empty containers and zeros are falsy; everything else is truthy.
    pub fn is_truthy(&self) -> bool {
        match self {
            PyValue::None => false,
            PyValue::Bool(b) => *b,
            PyValue::Int(i) => *i != 0,
            PyValue::Float(f) => *f != 0.0,
            PyValue::Str(s) => !s.is_empty(),
            PyValue::Bytes(b) => !b.is_empty(),
            PyValue::List(v) | PyValue::Tuple(v) => !v.is_empty(),
            PyValue::Dict(d) => !d.is_empty(),
            PyValue::UserFunc(_)
            | PyValue::Module(_)
            | PyValue::Instance { .. }
            | PyValue::Iter(_) => true,
        }
    }

    /// Python's `type(x).__name__` — short string identifying the type.
    pub fn type_name(&self) -> &'static str {
        match self {
            PyValue::None => "NoneType",
            PyValue::Bool(_) => "bool",
            PyValue::Int(_) => "int",
            PyValue::Float(_) => "float",
            PyValue::Str(_) => "str",
            PyValue::Bytes(_) => "bytes",
            PyValue::List(_) => "list",
            PyValue::Tuple(_) => "tuple",
            PyValue::Dict(_) => "dict",
            PyValue::UserFunc(_) => "function",
            PyValue::Module(_) => "module",
            PyValue::Instance { .. } => "instance",
            PyValue::Iter(_) => "iterator",
        }
    }
}

#[cfg(not(feature = "micropython"))]
pub struct PythonEnv {
    pub(crate) vars: BTreeMap<String, PyValue>,
    pub(crate) functions: BTreeMap<String, FuncDef>,
    /// Maps import alias → canonical module name, e.g. "np" → "numpy"
    pub(crate) module_aliases: BTreeMap<String, String>,
    /// Class definitions registered via `class Name:` blocks.  Method
    /// lookup walks the optional `parent` chain, so `super().method(...)`
    /// can reach inherited methods.
    pub(crate) classes: BTreeMap<String, ClassDef>,
}

#[cfg(not(feature = "micropython"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FuncKind {
    /// Regular instance method or top-level function.  First arg is
    /// conventionally `self` for methods; dispatcher binds it.
    Regular,
    /// `@classmethod` — first arg is the class (we pass class name as a
    /// `Module(name)` value so the body can do `cls()` to construct).
    ClassMethod,
    /// `@staticmethod` — no `self` / `cls` injected; called like a
    /// free function regardless of dispatch site.
    StaticMethod,
    /// `@property` — invoked at attribute-read time as `obj.x` (no parens).
    Property,
}

#[cfg(not(feature = "micropython"))]
#[derive(Clone)]
pub(crate) struct FuncDef {
    pub(crate) args: Vec<String>,
    pub(crate) lines: Vec<String>,
    /// Captured `@decorator` chain (top-down, in textual order).  Built-in
    /// decorators (`classmethod`, `staticmethod`, `property`) are removed
    /// from this list and reflected in `kind` instead; user decorators
    /// remain here and are applied at call time as `dec(result)`.
    pub(crate) decorators: Vec<String>,
    /// Whether the body contains a `yield` statement.  Detected at parse
    /// time; calling the function then runs the body to completion,
    /// collecting yielded values into a `List` returned to the caller —
    /// the eager-generator strategy described in the module preamble.
    pub(crate) is_generator: bool,
    /// Built-in-decorator role.  For most defs this is `Regular`; only
    /// `@classmethod` / `@staticmethod` / `@property` change it.
    pub(crate) kind: FuncKind,
}

/// Registered class.  Methods are stored as `FuncDef` with the same
/// arg-list semantics as top-level functions — the first parameter
/// (conventionally `self`) is supplied by the dispatcher when an
/// instance method is called.
#[cfg(not(feature = "micropython"))]
#[derive(Clone)]
pub(crate) struct ClassDef {
    pub(crate) name: String,
    /// Multiple-inheritance parents in declaration order.  Empty for root
    /// classes; single-element for classic single inheritance.
    pub(crate) parents: Vec<String>,
    /// C3-linearized MRO: starts with `name` and proceeds through ancestors
    /// in the order method-resolution should walk.  Computed at class-
    /// registration time so `lookup_method` is a single linear scan rather
    /// than a recursive parent-chain walk.
    pub(crate) mro: Vec<String>,
    pub(crate) methods: BTreeMap<String, FuncDef>,
    /// Class-level (shared) attributes — distinct from instance attrs.
    pub(crate) class_attrs: Vec<(String, PyValue)>,
}

#[cfg(not(feature = "micropython"))]
impl PythonEnv {
    pub fn new() -> Self {
        Self {
            vars: BTreeMap::new(),
            functions: BTreeMap::new(),
            module_aliases: BTreeMap::new(),
            classes: BTreeMap::new(),
        }
    }

    pub fn set(&mut self, name: &str, val: PyValue) {
        self.vars.insert(name.to_string(), val);
    }

    pub fn get(&self, name: &str) -> Option<PyValue> {
        if let Some(v) = self.vars.get(name) {
            return Some(v.clone());
        }
        match name {
            "model" => Some(PyValue::Str(String::from("/assets/models/test_abs.onnx"))),
            "input" => Some(PyValue::Bytes(alloc::vec![1, 2, 3, 4])),
            _ => None,
        }
    }

    pub fn define_func(&mut self, name: &str, args: Vec<String>, lines: Vec<String>) {
        let is_generator = lines.iter().any(|l| line_contains_yield(l));
        self.functions.insert(
            name.to_string(),
            FuncDef {
                args,
                lines,
                decorators: Vec::new(),
                is_generator,
                kind: FuncKind::Regular,
            },
        );
        self.vars
            .insert(name.to_string(), PyValue::UserFunc(name.to_string()));
    }

    /// As `define_func`, but with decorator metadata pre-baked.  Built-in
    /// decorator names are translated into `kind`; the rest pass through
    /// to `decorators` for call-time wrapping.
    pub fn define_func_decorated(
        &mut self,
        name: &str,
        args: Vec<String>,
        lines: Vec<String>,
        decorators: Vec<String>,
    ) {
        let is_generator = lines.iter().any(|l| line_contains_yield(l));
        let mut user_decorators: Vec<String> = Vec::new();
        let mut kind = FuncKind::Regular;
        for d in decorators {
            match d.as_str() {
                "classmethod" => kind = FuncKind::ClassMethod,
                "staticmethod" => kind = FuncKind::StaticMethod,
                "property" => kind = FuncKind::Property,
                _ => user_decorators.push(d),
            }
        }
        self.functions.insert(
            name.to_string(),
            FuncDef {
                args,
                lines,
                decorators: user_decorators,
                is_generator,
                kind,
            },
        );
        self.vars
            .insert(name.to_string(), PyValue::UserFunc(name.to_string()));
    }

    /// MRO-based method lookup.  Walks `class`'s MRO in order, returning
    /// the first match and the owning class name.  Honours
    /// multi-inheritance via the C3 linearization computed at class-
    /// registration time.
    pub(crate) fn lookup_method(&self, class: &str, method: &str) -> Option<(String, FuncDef)> {
        let mro: Vec<String> = self
            .classes
            .get(class)
            .map_or_else(|| alloc::vec![class.to_string()], |c| c.mro.clone());
        for cn in mro {
            if let Some(cls) = self.classes.get(&cn) {
                if let Some(f) = cls.methods.get(method) {
                    return Some((cn.clone(), f.clone()));
                }
            }
        }
        None
    }

    /// Look up a method starting *after* `from_class` in the MRO of
    /// `instance_class`.  Used by `super()` so `super().method()` skips
    /// the current class's override and finds the next implementation.
    pub(crate) fn lookup_method_after(
        &self,
        instance_class: &str,
        from_class: &str,
        method: &str,
    ) -> Option<(String, FuncDef)> {
        let mro: Vec<String> = self
            .classes
            .get(instance_class)
            .map(|c| c.mro.clone())
            .unwrap_or_default();
        let mut skip = true;
        for cn in mro {
            if skip {
                if cn == from_class {
                    skip = false;
                }
                continue;
            }
            if let Some(cls) = self.classes.get(&cn) {
                if let Some(f) = cls.methods.get(method) {
                    return Some((cn.clone(), f.clone()));
                }
            }
        }
        None
    }
}

/// Detect whether `line` carries a `yield` statement at the top level.
/// We cannot tokenize fully without a real parser, so we look for the
/// keyword as a whole-word match — `yield` followed by whitespace or
/// end-of-line — outside any string literal.
#[cfg(not(feature = "micropython"))]
fn line_contains_yield(line: &str) -> bool {
    let mut in_str: Option<char> = None;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if let Some(q) = in_str {
            if c == q && (i == 0 || bytes[i - 1] != b'\\') {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' {
            in_str = Some(c);
            i += 1;
            continue;
        }
        if c == '#' {
            return false; // comment runs to EOL
        }
        if line[i..].starts_with("yield") {
            let after = line.get(i + 5..).and_then(|s| s.chars().next());
            let before = if i == 0 {
                None
            } else {
                line[..i].chars().last()
            };
            let is_word_after = matches!(after, Some(c) if c.is_alphanumeric() || c == '_');
            let is_word_before = matches!(before, Some(c) if c.is_alphanumeric() || c == '_');
            if !is_word_after && !is_word_before {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Compute the C3-linearized MRO for `name` given its `parents` and the
/// existing `classes` registry.  Returns the linearization with `name`
/// itself as the first element.  On linearization failure (inconsistent
/// MRO — Python raises `TypeError` in that case) we fall back to a
/// best-effort depth-first ordering so class registration never panics.
///
/// Implements the algorithm from
/// `https://www.python.org/download/releases/2.3/mro`/ — `merge(L[parent_1],
/// L[parent_2], ..., parents)` where each L[X] is X's own MRO.
#[cfg(not(feature = "micropython"))]
fn compute_c3_mro(
    name: &str,
    parents: &[String],
    classes: &BTreeMap<String, ClassDef>,
) -> Vec<String> {
    if parents.is_empty() {
        return alloc::vec![name.to_string()];
    }
    let mut sequences: Vec<Vec<String>> = Vec::new();
    for p in parents {
        let parent_mro = classes
            .get(p)
            .map_or_else(|| alloc::vec![p.clone()], |c| c.mro.clone());
        sequences.push(parent_mro);
    }
    sequences.push(parents.to_vec());

    let mut result = alloc::vec![name.to_string()];
    loop {
        sequences.retain(|s| !s.is_empty());
        if sequences.is_empty() {
            return result;
        }
        // Find the first head that does not appear in the tail of any
        // other sequence.
        let mut chosen: Option<String> = None;
        'outer: for seq in &sequences {
            let head = &seq[0];
            for other in &sequences {
                if other.len() > 1 && other[1..].iter().any(|x| x == head) {
                    continue 'outer; // appears in some tail — skip
                }
            }
            chosen = Some(head.clone());
            break;
        }
        if let Some(h) = chosen {
            result.push(h.clone());
            for seq in &mut sequences {
                if seq.first().is_some_and(|x| x == &h) {
                    seq.remove(0);
                }
            }
        } else {
            fn dfs(cn: &str, classes: &BTreeMap<String, ClassDef>, seen: &mut Vec<String>) {
                if seen.iter().any(|x| x == cn) {
                    return;
                }
                seen.push(cn.to_string());
                if let Some(c) = classes.get(cn) {
                    for p in &c.parents {
                        dfs(p, classes, seen);
                    }
                }
            }

            // Inconsistent MRO — fall back to DFS so registration
            // doesn't fail.  Real Python would raise TypeError here.
            let mut seen: Vec<String> = result.clone();
            for p in parents {
                dfs(p, classes, &mut seen);
            }
            return seen;
        }
    }
}

#[cfg(not(feature = "micropython"))]
pub fn autocomplete(
    env: &PythonEnv,
    prefix: &str,
    out_suggestions: &mut [Option<([u8; 32], usize)>; 16],
) -> usize {
    let mut count = 0;
    let mut push = |s: &str| {
        if count >= 16 {
            return;
        }
        let mut buf = [0u8; 32];
        let len = core::cmp::min(s.len(), 32);
        buf[..len].copy_from_slice(&s.as_bytes()[..len]);
        for item in out_suggestions.iter().take(count) {
            if let Some((ex, elen)) = *item {
                if elen == len && ex[..len] == buf[..len] {
                    return;
                }
            }
        }
        out_suggestions[count] = Some((buf, len));
        count += 1;
    };

    for &b in &[
        "import", "print", "def", "if", "else", "for", "while", "return", "onnx", "cv2", "os",
    ] {
        if b.starts_with(prefix) {
            push(b);
        }
    }
    for k in env.vars.keys() {
        if k.starts_with(prefix) {
            push(k);
        }
    }
    count
}

#[cfg(not(feature = "micropython"))]
pub fn execute_script(source: &str, env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
    PY_LAST_SCRIPT_FAILED.store(false, core::sync::atomic::Ordering::Release);
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        if let Err(e) = execute_block(&lines, &mut i, 0, env, uart) {
            PY_LAST_SCRIPT_FAILED.store(true, core::sync::atomic::Ordering::Release);
            uart.write_line(&format!("Runtime Error: {e}"));
            break;
        }
    }
}

#[cfg(not(feature = "micropython"))]
pub fn execute_script_wrapped_single_input(
    source: &str,
    env: &mut PythonEnv,
    uart: &mut drivers::uart::Uart,
) {
    execute_script(source, env, uart);
}

// Fallback REPL line: same as execute_script for the hand-rolled interpreter.
#[cfg(not(feature = "micropython"))]
pub fn execute_repl_line(source: &str, env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
    execute_script(source, env, uart);
}

// Fallback REPL block: the hand-rolled interpreter already handles compound
// statements via execute_script's line/block walker, so route there.
#[cfg(not(feature = "micropython"))]
pub fn execute_repl_block(source: &str, env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
    execute_script(source, env, uart);
}

#[cfg(not(feature = "micropython"))]
pub fn execute_inline_command(source: &str, env: &mut PythonEnv, uart: &mut drivers::uart::Uart) {
    execute_repl_line(source, env, uart);
}

#[cfg(not(feature = "micropython"))]
#[derive(Copy, Clone)]
pub struct SandboxStatus {
    pub enabled: bool,
    pub storage_root: &'static str,
    pub memory_limit_bytes: usize,
    pub memory_used_bytes: usize,
    pub active_app_id_len: usize,
    pub active_app_id: [u8; 24],
}

#[cfg(not(feature = "micropython"))]
pub fn sandbox_enable(_enabled: bool) {}

#[cfg(not(feature = "micropython"))]
pub fn sandbox_set_active_app_id(_app_id: &str) -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn sandbox_clear_active_app_id() {}

#[cfg(not(feature = "micropython"))]
pub fn sandbox_set_memory_limit_bytes(_bytes: usize) {}

#[cfg(not(feature = "micropython"))]
pub fn sandbox_reset_usage() {}

#[cfg(not(feature = "micropython"))]
pub fn sandbox_status() -> SandboxStatus {
    SandboxStatus {
        enabled: false,
        storage_root: "/",
        memory_limit_bytes: usize::MAX,
        memory_used_bytes: 0,
        active_app_id_len: 0,
        active_app_id: [0; 24],
    }
}

#[cfg(not(feature = "micropython"))]
pub fn background_gui_supported() -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn interpreter_busy() -> bool {
    false
}

/// The fallback interpreter knows no import rule: a signed app does not run.
#[cfg(not(feature = "micropython"))]
pub fn execute_app(
    _launch: crate::kernel::app_identity::Launch,
    _env: &mut PythonEnv,
    uart: &mut crate::drivers::uart::Uart,
) {
    uart.write_line("app: refused - signed Python apps need a build with MicroPython");
}

#[cfg(not(feature = "micropython"))]
pub fn begin_foreground_gui_session() {}

#[cfg(not(feature = "micropython"))]
pub fn end_foreground_gui_session() {}

#[cfg(not(feature = "micropython"))]
pub fn arm_gc_lock_next_exec() {}

#[cfg(not(feature = "micropython"))]
pub fn foreground_gui_session_active() -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn background_app_active() -> bool {
    false
}

// Non-micropython stubs for the generated-GUI autostop (2026-10-28); the
// real ones live in micropython_impl next to the session fns.
#[cfg(not(feature = "micropython"))]
pub fn set_generated_gui_autostop_ms(_ms: u64) {}

#[cfg(not(feature = "micropython"))]
pub fn generated_gui_autostop_ms() -> u64 {
    0
}

#[cfg(not(feature = "micropython"))]
pub fn arm_generated_gui_autostop() {}

#[cfg(not(feature = "micropython"))]
pub fn disarm_generated_gui_autostop() {}

#[cfg(not(feature = "micropython"))]
pub fn enable_background_gui_polling() {}

#[cfg(not(feature = "micropython"))]
pub fn disable_background_gui_polling() {}

#[cfg(not(feature = "micropython"))]
pub fn background_gui_polling_allowed() -> bool {
    false
}

/// Returns `MicroPython` GC stats `(total, used, freed, max_free)` in bytes.
/// Always `(0, 0, 0, 0)` when the `micropython` feature is not enabled.
#[cfg(not(feature = "micropython"))]
pub fn gc_snapshot() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

#[cfg(not(feature = "micropython"))]
pub fn set_background_gui_polling_allowed(_allowed: bool) {}

#[cfg(not(feature = "micropython"))]
pub fn poll_background_gui(_uart: &mut drivers::uart::Uart) {}

#[cfg(not(feature = "micropython"))]
pub fn fresh_for_state(_name: &str, _uart: &mut crate::drivers::uart::Uart) -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn wipe_after_state(_name: &str, _uart: &mut crate::drivers::uart::Uart) {}

/// The fallback interpreter cannot start fresh: a caller that needs it must
/// refuse to run (2026-12-24).
#[cfg(not(feature = "micropython"))]
pub fn reset_interpreter() -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn wipe_heap() -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn last_reset_problem() -> Option<alloc::string::String> {
    use crate::kernel::script_marks::{problem_text, ResetProblem};
    problem_text(&[ResetProblem::NotBuilt])
}

#[cfg(not(feature = "micropython"))]
pub fn gc_canary_check(_label: &str) {}

#[cfg(not(feature = "micropython"))]
pub fn gc_canary_clobbered(_label: &str) -> bool {
    false
}

#[cfg(not(feature = "micropython"))]
pub fn last_exception_type(_out: &mut [u8]) -> usize {
    0
}

#[cfg(not(feature = "micropython"))]
pub fn last_exception_text(_out: &mut [u8]) -> usize {
    0
}

#[cfg(not(feature = "micropython"))]
fn append_u32_ascii(buf: &mut [u8], len: &mut usize, mut value: u32, min_width: usize) {
    let mut digits = [0u8; 10];
    let mut digits_len = 0usize;

    if value == 0 {
        digits[0] = 0;
        digits_len = 1;
    } else {
        while value > 0 && digits_len < digits.len() {
            digits[digits_len] = (value % 10) as u8;
            value /= 10;
            digits_len += 1;
        }
    }

    let zero_pad = min_width.saturating_sub(digits_len);
    for _ in 0..zero_pad {
        if *len >= buf.len() {
            return;
        }
        buf[*len] = b'0';
        *len += 1;
    }

    while digits_len > 0 {
        digits_len -= 1;
        if *len >= buf.len() {
            return;
        }
        buf[*len] = b'0' + digits[digits_len];
        *len += 1;
    }
}

#[cfg(not(feature = "micropython"))]
fn print_value(val: &PyValue, uart: &mut drivers::uart::Uart) {
    let s = format_value(val, /*for_repr=*/ false);
    uart.write(s.as_bytes());
}

/// Format a `PyValue` as a `String`.  When `for_repr` is true, the output
/// matches Python's `repr(x)` — strings are quoted, etc.  Otherwise it
/// matches `str(x)`.  Used by `str()`, `repr()`, `print_value`, and
/// `format()`.
#[cfg(not(feature = "micropython"))]
fn format_value(val: &PyValue, for_repr: bool) -> String {
    match val {
        PyValue::None => String::from("None"),
        PyValue::Bool(b) => String::from(if *b { "True" } else { "False" }),
        PyValue::Int(i) => format!("{i}"),
        PyValue::Float(f) => format_float(*f),
        PyValue::Str(s) => {
            if for_repr {
                let mut out = String::with_capacity(s.len() + 2);
                out.push('\'');
                for c in s.chars() {
                    match c {
                        '\'' => out.push_str("\\'"),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        '\r' => out.push_str("\\r"),
                        c => out.push(c),
                    }
                }
                out.push('\'');
                out
            } else {
                s.clone()
            }
        }
        PyValue::Bytes(b) => {
            let mut out = String::from("b'");
            for &byte in b {
                if byte == b'\\' {
                    out.push_str("\\\\");
                } else if byte == b'\'' {
                    out.push_str("\\'");
                } else if byte == b'\n' {
                    out.push_str("\\n");
                } else if byte == b'\t' {
                    out.push_str("\\t");
                } else if (0x20..0x7f).contains(&byte) {
                    out.push(byte as char);
                } else {
                    let _ = write!(out, "\\x{byte:02x}");
                }
            }
            out.push('\'');
            out
        }
        PyValue::List(v) => {
            let mut out = String::from("[");
            for (i, item) in v.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format_value(item, /*for_repr=*/ true));
            }
            out.push(']');
            out
        }
        PyValue::Tuple(v) => {
            let mut out = String::from("(");
            for (i, item) in v.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format_value(item, /*for_repr=*/ true));
            }
            // Python: a single-element tuple renders as `(x,)`.
            if v.len() == 1 {
                out.push(',');
            }
            out.push(')');
            out
        }
        PyValue::Dict(d) => {
            let mut out = String::from("{");
            for (i, (k, v)) in d.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format_value(k, /*for_repr=*/ true));
                out.push_str(": ");
                out.push_str(&format_value(v, /*for_repr=*/ true));
            }
            out.push('}');
            out
        }
        PyValue::UserFunc(n) => format!("<function {n}>"),
        PyValue::Module(n) => format!("<module '{n}'>"),
        PyValue::Instance { class_name, attrs } => {
            // CPython default: `<ClassName object>`.  We emit a brief
            // attribute dump in repr context to make REPL output useful
            // when no `__repr__` / `__str__` dunder is defined.  The
            // dunder-aware path lives in `format_value_dunder` which the
            // call sites that have an `env` available go through.
            if for_repr && !attrs.is_empty() {
                let mut out = format!("<{class_name} ");
                for (i, (k, v)) in attrs.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(k);
                    out.push('=');
                    out.push_str(&format_value(v, true));
                }
                out.push('>');
                out
            } else {
                format!("<{class_name} object>")
            }
        }
        PyValue::Iter(state) => {
            let s = state.borrow();
            format!("<iter pos={}/{}>", s.pos, s.items.len())
        }
    }
}

/// Dunder-aware variant of [`format_value`].  When `val` is an `Instance`
/// and the appropriate dunder method (`__str__` / `__repr__`) is defined,
/// invoke it and use its return value.  Falls back to the env-free
/// `format_value` for everything else (and for instances without the
/// dunder).  Used by `print` (str) and `repr()` (repr).
#[cfg(not(feature = "micropython"))]
fn format_value_dunder(val: &PyValue, for_repr: bool, env: &mut PythonEnv) -> String {
    if let PyValue::Instance { class_name, .. } = val {
        let dunder = if for_repr { "__repr__" } else { "__str__" };
        if let Some((_, fdef)) = env.lookup_method(class_name, dunder) {
            // Stash receiver under a temp name for invoke_instance_method.
            let tmp = format!("__fmt_recv_{}", env.vars.len());
            env.set(&tmp, val.clone());
            if let Ok(r) = invoke_instance_method(&tmp, &fdef, "", env) {
                env.vars.remove(&tmp);
                if let PyValue::Str(s) = r {
                    return s;
                }
                return format_value(&r, false);
            }
            env.vars.remove(&tmp);
        }
        // Fallback: __repr__ chain → __str__ when only __repr__ defined.
        if !for_repr {
            if let Some((_, fdef)) = env.lookup_method(class_name, "__repr__") {
                let tmp = format!("__fmt_recv_{}", env.vars.len());
                env.set(&tmp, val.clone());
                if let Ok(r) = invoke_instance_method(&tmp, &fdef, "", env) {
                    env.vars.remove(&tmp);
                    if let PyValue::Str(s) = r {
                        return s;
                    }
                    return format_value(&r, false);
                }
                env.vars.remove(&tmp);
            }
        }
    }
    format_value(val, for_repr)
}

/// Best-effort float formatter that mirrors Python's `repr(f)` for typical
/// values without dragging in the full `core::fmt::Float` machinery.  The
/// upstream interpreter uses a fixed 3-decimal-place format; we widen that
/// slightly and trim trailing zeros so `print(1.5)` shows `1.5`, not
/// `1.500`.  Integers-with-zero-fraction render as `N.0` to match Python.
#[cfg(not(feature = "micropython"))]
fn format_float(f: f32) -> String {
    if f.is_nan() {
        return String::from("nan");
    }
    if f.is_infinite() {
        return String::from(if f > 0.0 { "inf" } else { "-inf" });
    }
    let neg = f < 0.0;
    let abs = if neg { -f } else { f };
    let whole = abs as u32;
    // Use a scaled integer for 6 decimal digits, then trim trailing zeros.
    let scaled = ((abs - whole as f32) * 1_000_000.0) as u32;
    let mut frac_str = format!("{scaled:06}");
    while frac_str.ends_with('0') {
        frac_str.pop();
    }
    if frac_str.is_empty() {
        frac_str.push('0');
    }
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    let _ = write!(out, "{whole}.{frac_str}");
    out
}

#[cfg(not(feature = "micropython"))]
fn execute_block(
    lines: &[&str],
    line_idx: &mut usize,
    indent: usize,
    env: &mut PythonEnv,
    uart: &mut drivers::uart::Uart,
) -> Result<Option<PyValue>, String> {
    while *line_idx < lines.len() {
        let line_raw = lines[*line_idx];
        let trimmed = line_raw.trim();

        if trimmed.is_empty() || trimmed.starts_with('#') {
            *line_idx += 1;
            continue;
        }

        let current_indent = line_raw.len() - line_raw.trim_start().len();
        if current_indent < indent {
            return Ok(None);
        }

        let line = trimmed;

        if let Some(module) = line.strip_prefix("import ") {
            const KNOWN: &[&str] = &["os", "sys", "time", "onnx", "cv2", "numpy", "pandas"];

            let module = module.trim();
            if let Some(as_pos) = module.find(" as ") {
                let mod_name = module[..as_pos].trim();
                let alias = module[as_pos + 4..].trim();
                if KNOWN.contains(&mod_name) {
                    env.module_aliases
                        .insert(alias.to_string(), mod_name.to_string());
                } else {
                    uart.write_line(&format!("Warning: module {mod_name} not found"));
                }
            } else if !KNOWN.contains(&module) {
                uart.write_line(&format!("Warning: module {module} not found"));
            } else {
                env.module_aliases
                    .insert(module.to_string(), module.to_string());
            }
            *line_idx += 1;
        } else if let Some(after_at) = line.strip_prefix('@') {
            // Top-level decorator stacks attach to the next `def ...:`
            // (or further @-lines).  We collect them here, then look
            // ahead past blank/comment lines to find the def.  Anything
            // else flushes the stack with a warning.
            let mut stack: Vec<String> = Vec::new();
            let after_at = after_at.trim().to_string();
            stack.push(match after_at.find('(') {
                Some(p) => after_at[..p].trim().to_string(),
                None => after_at,
            });
            *line_idx += 1;
            // Pull additional decorator lines.
            while *line_idx < lines.len() {
                let nl = lines[*line_idx].trim();
                if nl.is_empty() || nl.starts_with('#') {
                    *line_idx += 1;
                    continue;
                }
                if let Some(after_at) = nl.strip_prefix('@') {
                    let after_at = after_at.trim().to_string();
                    stack.push(match after_at.find('(') {
                        Some(p) => after_at[..p].trim().to_string(),
                        None => after_at,
                    });
                    *line_idx += 1;
                } else {
                    break;
                }
            }
            // Now expect `def`.
            if *line_idx < lines.len() && lines[*line_idx].trim().starts_with("def ") {
                let dline = lines[*line_idx].trim().to_string();
                let rest = dline[4..].trim();
                if let Some(idx) = rest.find('(') {
                    let func_name = rest[..idx].trim().to_string();
                    let args_part = &rest[idx + 1..rest.len() - 1];
                    let args: Vec<String> = if args_part.is_empty() {
                        Vec::new()
                    } else {
                        args_part.split(',').map(|s| s.trim().to_string()).collect()
                    };
                    *line_idx += 1;
                    let mut func_lines = Vec::new();
                    let min_indent = indent + 1;
                    while *line_idx < lines.len() {
                        let next_line = lines[*line_idx];
                        let next_trim = next_line.trim();
                        if next_trim.is_empty() || next_trim.starts_with('#') {
                            *line_idx += 1;
                            continue;
                        }
                        let next_indent = next_line.len() - next_line.trim_start().len();
                        if next_indent >= min_indent {
                            func_lines.push(next_line.to_string());
                            *line_idx += 1;
                        } else {
                            break;
                        }
                    }
                    env.define_func_decorated(&func_name, args, func_lines, stack);
                } else {
                    *line_idx += 1;
                }
            }
        } else if let Some(rest) = line.strip_prefix("def ") {
            let rest = rest.trim();
            if let Some(idx) = rest.find('(') {
                let func_name = rest[..idx].trim();
                let args_part = &rest[idx + 1..rest.len() - 1];
                let args: Vec<String> = if args_part.is_empty() {
                    Vec::new()
                } else {
                    args_part.split(',').map(|s| s.trim().to_string()).collect()
                };

                *line_idx += 1;
                let mut func_lines = Vec::new();
                let min_indent = indent + 1;

                while *line_idx < lines.len() {
                    let next_line = lines[*line_idx];
                    let next_trim = next_line.trim();
                    if next_trim.is_empty() || next_trim.starts_with('#') {
                        *line_idx += 1; // Actually inside func def we should skip but handle properly?
                                        // For simplicity, skip here doesn't advance past func end if properly indented.
                        continue;
                    }
                    let next_indent = next_line.len() - next_line.trim_start().len();
                    if next_indent >= min_indent {
                        func_lines.push(next_line.to_string());
                        *line_idx += 1;
                    } else {
                        break;
                    }
                }
                env.define_func(func_name, args, func_lines);
            } else {
                *line_idx += 1;
            }
        } else if let Some(rest) = line.strip_prefix("class ") {
            // Class system: `class Name:` / `class Name(Parent):` /
            // `class Name(P1, P2, ...):` with C3-linearized MRO.  Body
            // lines accept:
            //   * `def name(self, ...):` — method, with optional
            //      preceding `@decorator` lines (built-ins
            //      classmethod / staticmethod / property are recognised;
            //      user-defined decorators are stored for call-time
            //      wrapping).
            //   * `name = expr` — class-level attribute.
            // Method bodies retain verbatim, including any `yield`
            // statements (detected at parse time → `is_generator`).
            let rest = rest.trim();
            let head = rest.trim_end_matches(':').trim();
            let (class_name, parents) = if let Some(open) = head.find('(') {
                let n = head[..open].trim().to_string();
                let p_end = head.rfind(')').unwrap_or(head.len());
                let p_inner = head[open + 1..p_end].trim();
                let parents: Vec<String> = if p_inner.is_empty() {
                    Vec::new()
                } else {
                    split_top_level_commas(p_inner)
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && s != "object")
                        .collect()
                };
                (n, parents)
            } else {
                (head.to_string(), Vec::new())
            };
            *line_idx += 1;
            let mut body_lines: Vec<String> = Vec::new();
            let min_indent = indent + 1;
            while *line_idx < lines.len() {
                let next_line = lines[*line_idx];
                let next_trim = next_line.trim();
                if next_trim.is_empty() || next_trim.starts_with('#') {
                    *line_idx += 1;
                    continue;
                }
                let next_indent = next_line.len() - next_line.trim_start().len();
                if next_indent >= min_indent {
                    body_lines.push(next_line.to_string());
                    *line_idx += 1;
                } else {
                    break;
                }
            }
            // Walk body collecting decorator stacks, methods, and
            // class-level attribute assignments.
            let mut methods: BTreeMap<String, FuncDef> = BTreeMap::new();
            let mut class_attrs: Vec<(String, PyValue)> = Vec::new();
            let mut pending_decorators: Vec<String> = Vec::new();
            let mut bi = 0usize;
            while bi < body_lines.len() {
                let bline = body_lines[bi].trim().to_string();
                if let Some(after_at) = bline.strip_prefix('@') {
                    // `@name` or `@name(args)` — strip leading '@', take
                    // up to the first '(' or end so call-form decorators
                    // record only the bare name (we don't yet pass
                    // decorator arguments to the wrap site).
                    let after_at = after_at.trim().to_string();
                    let dec_name = match after_at.find('(') {
                        Some(p) => after_at[..p].trim().to_string(),
                        None => after_at,
                    };
                    pending_decorators.push(dec_name);
                    bi += 1;
                    continue;
                }
                if let Some(mrest) = bline.strip_prefix("def ") {
                    let mrest = mrest.trim();
                    if let Some(idx) = mrest.find('(') {
                        let m_name = mrest[..idx].trim().to_string();
                        let m_args_part = &mrest[idx + 1..mrest.len() - 1];
                        let m_args: Vec<String> = if m_args_part.is_empty() {
                            Vec::new()
                        } else {
                            m_args_part
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .collect()
                        };
                        bi += 1;
                        let class_body_indent = body_lines[bi.saturating_sub(1)]
                            .len()
                            .saturating_sub(body_lines[bi.saturating_sub(1)].trim_start().len());
                        let method_min_indent = class_body_indent + 1;
                        let mut m_lines: Vec<String> = Vec::new();
                        while bi < body_lines.len() {
                            let l = &body_lines[bi];
                            let trimmed = l.trim();
                            if trimmed.is_empty() || trimmed.starts_with('#') {
                                bi += 1;
                                continue;
                            }
                            let li = l.len() - l.trim_start().len();
                            if li >= method_min_indent {
                                m_lines.push(l.clone());
                                bi += 1;
                            } else {
                                break;
                            }
                        }
                        // Translate built-in decorators into FuncKind;
                        // user-defined decorators stay in the chain for
                        // call-time wrapping.
                        let mut user_decorators: Vec<String> = Vec::new();
                        let mut kind = FuncKind::Regular;
                        let stack = core::mem::take(&mut pending_decorators);
                        for d in stack {
                            match d.as_str() {
                                "classmethod" => kind = FuncKind::ClassMethod,
                                "staticmethod" => kind = FuncKind::StaticMethod,
                                "property" => kind = FuncKind::Property,
                                _ => user_decorators.push(d),
                            }
                        }
                        let is_generator = m_lines.iter().any(|l| line_contains_yield(l));
                        methods.insert(
                            m_name,
                            FuncDef {
                                args: m_args,
                                lines: m_lines,
                                decorators: user_decorators,
                                is_generator,
                                kind,
                            },
                        );
                        continue;
                    }
                    bi += 1;
                } else if let Some(eq) = bline.find('=') {
                    if eq > 0
                        && bline.as_bytes()[eq - 1] != b'!'
                        && bline.as_bytes()[eq - 1] != b'<'
                        && bline.as_bytes()[eq - 1] != b'>'
                        && bline.as_bytes()[eq - 1] != b'='
                    {
                        let name = bline[..eq].trim().to_string();
                        let rhs = bline[eq + 1..].trim();
                        let v = eval_expr(rhs, env).unwrap_or(PyValue::None);
                        class_attrs.push((name, v));
                    }
                    bi += 1;
                } else {
                    bi += 1;
                }
            }
            // Compute MRO before insertion so the class definition is
            // immutable from this point.
            let mro = compute_c3_mro(&class_name, &parents, &env.classes);
            env.classes.insert(
                class_name.clone(),
                ClassDef {
                    name: class_name.clone(),
                    parents,
                    mro,
                    methods,
                    class_attrs,
                },
            );
            env.set(&class_name, PyValue::UserFunc(class_name.clone()));
        } else if let Some(content) = line.strip_prefix("if ") {
            let content = content.trim();
            if let Some(colon_idx) = content.find(':') {
                let cond_str = content[..colon_idx].trim();
                let val = eval_expr(cond_str, env)?;
                *line_idx += 1;

                if val.is_truthy() {
                    execute_block(lines, line_idx, indent + 2, env, uart)?;
                } else {
                    // Skip block
                    while *line_idx < lines.len() {
                        let next_line = lines[*line_idx];
                        if next_line.trim().is_empty() {
                            *line_idx += 1;
                            continue;
                        }
                        if (next_line.len() - next_line.trim_start().len()) > indent {
                            *line_idx += 1;
                        } else {
                            break;
                        }
                    }
                }
            } else {
                *line_idx += 1;
            }
        } else if let Some(rest) = line.strip_prefix("for ") {
            let rest = rest.trim();
            if let Some(in_idx) = rest.find(" in ") {
                let var_name = rest[..in_idx].trim();
                let iter_part = rest[in_idx + 4..].trim();
                if let Some(colon_idx) = iter_part.find(':') {
                    let iter_expr = iter_part[..colon_idx].trim();
                    let iter_val = eval_expr(iter_expr, env)?;
                    *line_idx += 1;

                    // Capture block
                    let mut block_lines = Vec::new();
                    let temp_start_idx = *line_idx;
                    let mut temp_idx = temp_start_idx;

                    while temp_idx < lines.len() {
                        let l = lines[temp_idx];
                        if l.trim().is_empty() {
                            temp_idx += 1;
                            continue;
                        }
                        if (l.len() - l.trim_start().len()) > indent {
                            block_lines.push(l);
                            temp_idx += 1;
                        } else {
                            break;
                        }
                    }
                    let block_end_idx = temp_idx;

                    if let PyValue::Int(limit) = iter_val {
                        // Range iteration
                        let blk_vec_str: Vec<&str> = block_lines.clone();
                        for i in 0..limit {
                            env.set(var_name, PyValue::Int(i));
                            let mut blk_i = 0;
                            execute_block(&blk_vec_str, &mut blk_i, indent + 2, env, uart)?;
                        }
                    }
                    *line_idx = block_end_idx;
                } else {
                    *line_idx += 1;
                }
            } else {
                *line_idx += 1;
            }
        } else if line.starts_with("print(") || line.starts_with("print ") {
            // Support both print(expr) and Python-2-style print expr.
            // Multiple comma-separated args are joined with single
            // spaces — matches CPython's `print(a, b, c)` default.  The
            // dunder-aware formatter routes through __str__ when the
            // value is a class instance.
            let content = if line.starts_with("print(") {
                &line[6..line.len() - 1]
            } else {
                line[6..].trim()
            };
            let parts = split_top_level_commas(content);
            for (i, p) in parts.iter().enumerate() {
                if i > 0 {
                    uart.write(b" ");
                }
                let val = eval_expr(p, env)?;
                let s = format_value_dunder(&val, false, env);
                uart.write(s.as_bytes());
            }
            uart.write_line("");
            *line_idx += 1;
        } else if let Some(expr) = line.strip_prefix("return ") {
            // Fully-fledged return: evaluate the expression so the
            // caller actually receives the value.  The previous behaviour
            // returned None unconditionally — leftover from an earlier
            // stub pass.
            let expr = expr.trim();
            let v = if expr.is_empty() {
                PyValue::None
            } else {
                eval_expr(expr, env)?
            };
            *line_idx += 1;
            return Ok(Some(v));
        } else if line == "return" {
            *line_idx += 1;
            return Ok(Some(PyValue::None));
        } else if line.starts_with("yield ") || line == "yield" {
            // Eager-generator append: evaluate the expression and push
            // it onto the per-call `__yielded__` list.  When the body
            // returns, `invoke_instance_method` (or the free-function
            // call path) harvests the list and returns it as the
            // generator's iterable.  This is "eager" in the sense that
            // every yielded value is computed up front rather than on
            // each `next()` — pragmatic for an interpreter without
            // coroutine state.
            let expr = if line.len() > 6 { line[6..].trim() } else { "" };
            let v = if expr.is_empty() {
                PyValue::None
            } else {
                eval_expr(expr, env)?
            };
            if let Some(PyValue::List(mut items)) = env.vars.remove("__yielded__") {
                items.push(v);
                env.vars
                    .insert("__yielded__".to_string(), PyValue::List(items));
            } else {
                // Outside a generator context — silently ignore so REPL
                // scratch with stray `yield` doesn't crash.  Real Python
                // would SyntaxError here.
            }
            *line_idx += 1;
        } else if line.starts_with("raise ") || line == "raise" {
            // raise / raise X / raise X(msg) — surface as a Result::Err.
            // The exception type identifiers are accepted as marker
            // strings by call_builtin; the caller's `try`/`except` is
            // responsible for matching.  Free-standing `raise` re-raises
            // a generic RuntimeError since we don't track a current
            // exception slot.
            let rest = if line.len() > 6 { line[6..].trim() } else { "" };
            if rest.is_empty() {
                return Err(String::from("RuntimeError"));
            }
            return Err(rest.to_string());
        } else {
            // Check for assignment first (must have '=' not preceded by <, >, !, =)
            let is_assign = line.contains('=')
                && !line.starts_with('=')
                && line.find('=').is_some_and(|i| {
                    let b = line.as_bytes();
                    i > 0
                        && b[i - 1] != b'!'
                        && b[i - 1] != b'<'
                        && b[i - 1] != b'>'
                        && b[i - 1] != b'='
                        && (i + 1 >= b.len() || b[i + 1] != b'=')
                });
            if is_assign {
                if let Some((lhs, rhs)) = line.split_once('=') {
                    let val = eval_expr(rhs.trim(), env)?;
                    let lhs_t = lhs.trim();
                    if let Some(dot) = lhs_t.find('.') {
                        // Attribute assignment: `obj.attr = value`.
                        //   * If the class defines `__setattr__`, call it
                        //     (this is the `__setattr__(self, name, value)`
                        //     dunder protocol — overrides every direct
                        //     write so subclasses can interpose).
                        //   * Otherwise mutate the receiver's `attrs` Vec
                        //     in-place; create the entry if absent.
                        let receiver = lhs_t[..dot].trim();
                        let attr = lhs_t[dot + 1..].trim();
                        let recv_val = env.vars.get(receiver).cloned();
                        if let Some(PyValue::Instance { class_name, .. }) = &recv_val {
                            if let Some((_, fdef)) = env.lookup_method(class_name, "__setattr__") {
                                // Synthesize the call with the attribute
                                // name as a quoted string and the value
                                // as its repr (so any literal type
                                // round-trips).
                                let arg_str = format!("'{}', {}", attr, format_value(&val, true));
                                let _ = invoke_instance_method(receiver, &fdef, &arg_str, env)?;
                                *line_idx += 1;
                                continue;
                            }
                        }
                        let mut updated_inst: Option<PyValue> = None;
                        if let Some(PyValue::Instance {
                            class_name,
                            mut attrs,
                        }) = recv_val
                        {
                            let mut found = false;
                            for (k, v) in &mut attrs {
                                if k == attr {
                                    *v = val.clone();
                                    found = true;
                                    break;
                                }
                            }
                            if !found {
                                attrs.push((attr.to_string(), val.clone()));
                            }
                            updated_inst = Some(PyValue::Instance { class_name, attrs });
                        }
                        if let Some(new_val) = updated_inst {
                            env.vars.insert(receiver.to_string(), new_val);
                        }
                    } else {
                        env.set(lhs_t, val);
                    }
                }
            } else {
                // Bare expression — evaluate and display (REPL auto-print)
                let val = eval_expr(line, env)?;
                if val != PyValue::None {
                    print_value(&val, uart);
                    uart.write_line("");
                }
            }
            *line_idx += 1;
        }
    }
    Ok(None)
}

#[cfg(not(feature = "micropython"))]
fn eval_numpy_call(func: &str, args: &str, env: &mut PythonEnv) -> Result<PyValue, String> {
    match func {
        "array" => {
            let val = eval_expr(args.trim(), env)?;
            Ok(match val {
                PyValue::List(v) => PyValue::List(v),
                other => PyValue::List(alloc::vec![other]),
            })
        }
        "zeros" => {
            let n = eval_expr(args.trim(), env)?.as_int().unwrap_or(0).max(0) as usize;
            Ok(PyValue::List(alloc::vec![PyValue::Float(0.0); n]))
        }
        "ones" => {
            let n = eval_expr(args.trim(), env)?.as_int().unwrap_or(0).max(0) as usize;
            Ok(PyValue::List(alloc::vec![PyValue::Float(1.0); n]))
        }
        "arange" => {
            let parts: Vec<i32> = args
                .split(',')
                .filter_map(|s| s.trim().parse::<i32>().ok())
                .collect();
            let (start, stop, step) = match parts.len() {
                1 => (0, parts[0], 1),
                2 => (parts[0], parts[1], 1),
                3 => (parts[0], parts[1], parts[2]),
                _ => return Ok(PyValue::List(Vec::new())),
            };
            let mut v = Vec::new();
            let mut i = start;
            while (step > 0 && i < stop) || (step < 0 && i > stop) {
                v.push(PyValue::Int(i));
                i += step;
            }
            Ok(PyValue::List(v))
        }
        "linspace" => {
            let parts: Vec<f32> = args
                .split(',')
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect();
            if parts.len() < 3 {
                return Ok(PyValue::List(Vec::new()));
            }
            let (start, stop, n) = (parts[0], parts[1], parts[2] as usize);
            let v = (0..n)
                .map(|i| {
                    let t = if n > 1 {
                        i as f32 / (n - 1) as f32
                    } else {
                        0.0
                    };
                    PyValue::Float(start + t * (stop - start))
                })
                .collect();
            Ok(PyValue::List(v))
        }
        "sum" => {
            let val = eval_expr(args.trim(), env)?;
            let s: f32 = if let PyValue::List(v) = val {
                v.iter()
                    .filter_map(|x| match x {
                        PyValue::Float(f) => Some(*f),
                        PyValue::Int(i) => Some(*i as f32),
                        _ => None,
                    })
                    .sum()
            } else {
                0.0
            };
            Ok(PyValue::Float(s))
        }
        "mean" => {
            let val = eval_expr(args.trim(), env)?;
            if let PyValue::List(v) = val {
                let nums: Vec<f32> = v
                    .iter()
                    .filter_map(|x| match x {
                        PyValue::Float(f) => Some(*f),
                        PyValue::Int(i) => Some(*i as f32),
                        _ => None,
                    })
                    .collect();
                if nums.is_empty() {
                    return Ok(PyValue::Float(0.0));
                }
                let s: f32 = nums.iter().sum();
                Ok(PyValue::Float(s / nums.len() as f32))
            } else {
                Ok(PyValue::Float(0.0))
            }
        }
        "min" => {
            let val = eval_expr(args.trim(), env)?;
            if let PyValue::List(v) = val {
                let m = v
                    .iter()
                    .filter_map(|x| match x {
                        PyValue::Float(f) => Some(*f),
                        PyValue::Int(i) => Some(*i as f32),
                        _ => None,
                    })
                    .fold(f32::INFINITY, f32::min);
                Ok(PyValue::Float(m))
            } else {
                Ok(PyValue::None)
            }
        }
        "max" => {
            let val = eval_expr(args.trim(), env)?;
            if let PyValue::List(v) = val {
                let m = v
                    .iter()
                    .filter_map(|x| match x {
                        PyValue::Float(f) => Some(*f),
                        PyValue::Int(i) => Some(*i as f32),
                        _ => None,
                    })
                    .fold(f32::NEG_INFINITY, f32::max);
                Ok(PyValue::Float(m))
            } else {
                Ok(PyValue::None)
            }
        }
        "dot" => {
            // np.dot(a, b) — split on the outermost comma
            let comma = args.find(',').unwrap_or(args.len());
            let a_str = args[..comma].trim();
            let b_str = if comma < args.len() {
                args[comma + 1..].trim()
            } else {
                ""
            };
            let a = eval_expr(a_str, env)?;
            let b = eval_expr(b_str, env)?;
            if let (PyValue::List(av), PyValue::List(bv)) = (a, b) {
                let s: f32 = av
                    .iter()
                    .zip(bv.iter())
                    .filter_map(|(x, y)| {
                        let xf = match x {
                            PyValue::Float(f) => Some(*f),
                            PyValue::Int(i) => Some(*i as f32),
                            _ => None,
                        };
                        let yf = match y {
                            PyValue::Float(f) => Some(*f),
                            PyValue::Int(i) => Some(*i as f32),
                            _ => None,
                        };
                        xf.zip(yf).map(|(a, b)| a * b)
                    })
                    .sum();
                Ok(PyValue::Float(s))
            } else {
                Ok(PyValue::Float(0.0))
            }
        }
        "len" | "shape" => {
            let val = eval_expr(args.trim(), env)?;
            Ok(PyValue::Int(match val {
                PyValue::List(v) => v.len() as i32,
                _ => 0,
            }))
        }
        _ => Ok(PyValue::None),
    }
}

/// Split `s` on top-level `,` — i.e. commas that are NOT inside nested
/// brackets `()` `[]` `{}` or string quotes.  Used for argument lists,
/// list literals, tuple literals, and dict literals so `min([1,2,3], 4)`
/// or `dict{a:[1,2]}` parse correctly instead of being flattened by a naive
/// `split(',')`.
#[cfg(not(feature = "micropython"))]
fn split_top_level_commas(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth: i32 = 0;
    let mut in_str: Option<char> = None;
    let mut cur = String::new();
    let mut prev_escape = false;
    for c in s.chars() {
        if let Some(q) = in_str {
            cur.push(c);
            if !prev_escape && c == q {
                in_str = None;
            }
            prev_escape = !prev_escape && c == '\\';
            continue;
        }
        match c {
            '\'' | '"' => {
                in_str = Some(c);
                cur.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
        prev_escape = false;
    }
    let tail = cur.trim();
    if !tail.is_empty() || !parts.is_empty() {
        parts.push(tail.to_string());
    }
    parts
}

/// Iterate any sequence-shaped `PyValue` as a `Vec<PyValue>`.  `Str` yields
/// its chars as 1-char strings; `Bytes` yields integer byte values; `Dict`
/// yields its keys (matching Python's `for k in d:` semantics); `Iter`
/// yields the *remaining* items from its current position.
#[cfg(not(feature = "micropython"))]
fn iter_sequence(val: &PyValue) -> Vec<PyValue> {
    match val {
        PyValue::List(v) | PyValue::Tuple(v) => v.clone(),
        PyValue::Str(s) => s.chars().map(|c| PyValue::Str(c.to_string())).collect(),
        PyValue::Bytes(b) => b.iter().map(|&x| PyValue::Int(i32::from(x))).collect(),
        PyValue::Dict(d) => d.iter().map(|(k, _)| k.clone()).collect(),
        PyValue::Iter(state) => {
            let s = state.borrow();
            s.items[s.pos..].to_vec()
        }
        _ => Vec::new(),
    }
}

/// Comparison helper for `sorted` / `min` / `max` / equality semantics.
/// Returns `Ordering::Equal` for incompatible types so sorts don't panic;
/// in real Python this is a `TypeError`, but the CLI shell prefers
/// best-effort.
#[cfg(not(feature = "micropython"))]
fn compare_values(a: &PyValue, b: &PyValue) -> core::cmp::Ordering {
    use core::cmp::Ordering;
    match (a, b) {
        (PyValue::Int(x), PyValue::Int(y)) => x.cmp(y),
        (PyValue::Float(x), PyValue::Float(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (PyValue::Int(x), PyValue::Float(y)) => {
            (*x as f32).partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (PyValue::Float(x), PyValue::Int(y)) => {
            x.partial_cmp(&(*y as f32)).unwrap_or(Ordering::Equal)
        }
        (PyValue::Bool(x), PyValue::Bool(y)) => x.cmp(y),
        (PyValue::Bool(x), PyValue::Int(y)) => i32::from(*x).cmp(y),
        (PyValue::Int(x), PyValue::Bool(y)) => x.cmp(&i32::from(*y)),
        (PyValue::Str(x), PyValue::Str(y)) => x.cmp(y),
        (PyValue::Bytes(x), PyValue::Bytes(y)) => x.cmp(y),
        _ => Ordering::Equal,
    }
}

/// FNV-1a 32-bit hash — `hash()` builtin output.  Matches no real Python
/// hash but is stable + fast and good enough for `set`-like dedup the
/// shell users want from `hash(x)`.
#[cfg(not(feature = "micropython"))]
fn fnv1a_hash(bytes: &[u8]) -> i32 {
    let mut h: u32 = 2_166_136_261;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h as i32
}

#[cfg(not(feature = "micropython"))]
fn hash_value(val: &PyValue) -> Result<i32, String> {
    match val {
        PyValue::None => Ok(0),
        PyValue::Bool(b) => Ok(i32::from(*b)),
        PyValue::Int(i) => Ok(*i),
        PyValue::Float(f) => Ok(fnv1a_hash(&f.to_bits().to_le_bytes())),
        PyValue::Str(s) | PyValue::Module(s) => Ok(fnv1a_hash(s.as_bytes())),
        PyValue::Bytes(b) => Ok(fnv1a_hash(b)),
        PyValue::Tuple(v) => {
            // Recursively hash; concatenate the bytes via FNV's own
            // accumulation by hashing each child and folding.
            let mut acc: u32 = 2_166_136_261;
            for item in v {
                let h = hash_value(item)? as u32;
                for &b in &h.to_le_bytes() {
                    acc ^= u32::from(b);
                    acc = acc.wrapping_mul(16_777_619);
                }
            }
            Ok(acc as i32)
        }
        PyValue::List(_)
        | PyValue::Dict(_)
        | PyValue::UserFunc(_)
        | PyValue::Instance { .. }
        | PyValue::Iter(_) => Err(format!("unhashable type: '{}'", val.type_name())),
    }
}

/// Centralized Python-builtin dispatcher.  Keeps `eval_expr`'s call site
/// short by handling every recognized builtin name here.  Returns `Ok(None)`
/// when `fname` is not a builtin (caller falls through to user-function /
/// variable lookup).
#[cfg(not(feature = "micropython"))]
fn call_builtin(
    fname: &str,
    arg_content: &str,
    env: &mut PythonEnv,
) -> Result<Option<PyValue>, String> {
    let arg_strs = split_top_level_commas(arg_content);
    let arg_count = arg_strs.len();
    let eval_one = |idx: usize, env: &mut PythonEnv| -> Result<PyValue, String> {
        eval_expr(arg_strs.get(idx).map_or("", |s| s.as_str()), env)
    };
    let eval_all = |env: &mut PythonEnv| -> Result<Vec<PyValue>, String> {
        let mut out = Vec::with_capacity(arg_count);
        for s in &arg_strs {
            out.push(eval_expr(s, env)?);
        }
        Ok(out)
    };
    let need = |min_a: usize, max_a: usize, name: &str| -> Result<(), String> {
        if arg_count < min_a || arg_count > max_a {
            return Err(format!(
                "{name}: expected {min_a}..{max_a} args, got {arg_count}"
            ));
        }
        Ok(())
    };

    let result: PyValue = match fname {
        // ── numeric ───────────────────────────────────────────────────────
        "abs" => {
            need(1, 1, "abs")?;
            match eval_one(0, env)? {
                PyValue::Int(i) => PyValue::Int(i.wrapping_abs()),
                PyValue::Float(f) => PyValue::Float(f.abs()),
                PyValue::Bool(b) => PyValue::Int(i32::from(b)),
                _ => return Err(String::from("abs: bad operand type")),
            }
        }
        "min" => builtin_min_max(&arg_strs, env, /*pick_min=*/ true)?,
        "max" => builtin_min_max(&arg_strs, env, /*pick_min=*/ false)?,
        "sum" => {
            // sum(iterable, start=0)
            if !(1..=2).contains(&arg_count) {
                return Err(format!("sum: expected 1..2 args, got {arg_count}"));
            }
            let iterable = eval_one(0, env)?;
            let start = if arg_count == 2 {
                eval_one(1, env)?
            } else {
                PyValue::Int(0)
            };
            let mut as_float = matches!(start, PyValue::Float(_));
            let items = iter_sequence(&iterable);
            for item in &items {
                if matches!(item, PyValue::Float(_)) {
                    as_float = true;
                }
            }
            if as_float {
                let mut acc = start.as_float().unwrap_or(0.0);
                for item in &items {
                    acc += item.as_float().unwrap_or(0.0);
                }
                PyValue::Float(acc)
            } else {
                let mut acc = start.as_int().unwrap_or(0);
                for item in &items {
                    acc = acc.wrapping_add(item.as_int().unwrap_or(0));
                }
                PyValue::Int(acc)
            }
        }
        "round" => {
            // round(number, ndigits=0)
            if !(1..=2).contains(&arg_count) {
                return Err(format!("round: expected 1..2 args, got {arg_count}"));
            }
            let n = eval_one(0, env)?.as_float().unwrap_or(0.0);
            let ndigits = if arg_count == 2 {
                eval_one(1, env)?.as_int().unwrap_or(0)
            } else {
                0
            };
            // 10^ndigits via integer exponentiation; clamp to [0, 9] to
            // avoid catastrophic overflow on the f32 multiply.  Use libm
            // for the rounding step — `f32::round` is in `std`, not core.
            let pow10: f32 = (10i64).pow(ndigits.clamp(0, 9) as u32) as f32;
            let scaled = libm::roundf(n * pow10) / pow10;
            if ndigits == 0 {
                PyValue::Int(scaled as i32)
            } else {
                PyValue::Float(scaled)
            }
        }
        "pow" => {
            // pow(base, exp) or pow(base, exp, mod)
            if !(2..=3).contains(&arg_count) {
                return Err(format!("pow: expected 2..3 args, got {arg_count}"));
            }
            let base = eval_one(0, env)?;
            let exp = eval_one(1, env)?;
            // Float path for any non-integer operand or negative exponent.
            let base_f = base.as_float().unwrap_or(0.0);
            let exp_f = exp.as_float().unwrap_or(0.0);
            let want_float = matches!(base, PyValue::Float(_))
                || matches!(exp, PyValue::Float(_))
                || exp_f < 0.0
                || arg_count == 3;
            if want_float {
                // libm uses f64; cast in/out for the f32-typed PyValue.
                PyValue::Float(libm::pow(f64::from(base_f), f64::from(exp_f)) as f32)
            } else {
                let b = base.as_int().unwrap_or(0);
                let e = exp.as_int().unwrap_or(0).max(0) as u32;
                let m = if arg_count == 3 {
                    eval_one(2, env)?.as_int().unwrap_or(0)
                } else {
                    0
                };
                if arg_count == 3 {
                    if m == 0 {
                        return Err(String::from("pow: mod by zero"));
                    }
                    let mut r: i64 = 1;
                    let mut bb = i64::from(b).rem_euclid(i64::from(m));
                    let mut ee = e;
                    while ee > 0 {
                        if ee & 1 == 1 {
                            r = (r * bb).rem_euclid(i64::from(m));
                        }
                        bb = (bb * bb).rem_euclid(i64::from(m));
                        ee >>= 1;
                    }
                    PyValue::Int(r as i32)
                } else {
                    // `f32::powi` is in std; libm has `pow(f64, f64)` only.
                    // Manual i32 exponentiation suffices for the no-mod path.
                    let mut acc: i64 = 1;
                    for _ in 0..e {
                        acc = acc.saturating_mul(i64::from(b));
                    }
                    PyValue::Int(acc as i32)
                }
            }
        }
        "divmod" => {
            need(2, 2, "divmod")?;
            let a = eval_one(0, env)?.as_int().unwrap_or(0);
            let b = eval_one(1, env)?.as_int().unwrap_or(1);
            if b == 0 {
                return Err(String::from("divmod: division by zero"));
            }
            PyValue::Tuple(alloc::vec![
                PyValue::Int(a.div_euclid(b)),
                PyValue::Int(a.rem_euclid(b)),
            ])
        }

        // ── conversions ──────────────────────────────────────────────────
        "int" => {
            // int() -> 0; int(x) coerce; int(s, base) parse
            if arg_count == 0 {
                PyValue::Int(0)
            } else if arg_count == 1 {
                match eval_one(0, env)? {
                    PyValue::Int(i) => PyValue::Int(i),
                    PyValue::Bool(b) => PyValue::Int(i32::from(b)),
                    PyValue::Float(f) => PyValue::Int(f as i32),
                    PyValue::Str(s) => match s.trim().parse::<i32>() {
                        Ok(i) => PyValue::Int(i),
                        Err(_) => return Err(format!("int: invalid literal: '{s}'")),
                    },
                    other => return Err(format!("int: bad operand type '{}'", other.type_name())),
                }
            } else if arg_count == 2 {
                let s = match eval_one(0, env)? {
                    PyValue::Str(s) => s,
                    other => {
                        return Err(format!(
                            "int: base requires str, got '{}'",
                            other.type_name()
                        ))
                    }
                };
                let base = eval_one(1, env)?.as_int().unwrap_or(10) as u32;
                if !(2..=36).contains(&base) {
                    return Err(String::from("int: base out of range"));
                }
                match i32::from_str_radix(s.trim(), base) {
                    Ok(i) => PyValue::Int(i),
                    Err(_) => return Err(format!("int: invalid literal '{s}' base {base}")),
                }
            } else {
                return Err(format!("int: too many args ({arg_count})"));
            }
        }
        "float" => {
            if arg_count == 0 {
                PyValue::Float(0.0)
            } else {
                need(1, 1, "float")?;
                let v = eval_one(0, env)?;
                match v.as_float() {
                    Some(f) => PyValue::Float(f),
                    None => return Err(format!("float: bad operand '{}'", v.type_name())),
                }
            }
        }
        "bool" => {
            if arg_count == 0 {
                PyValue::Bool(false)
            } else {
                need(1, 1, "bool")?;
                PyValue::Bool(eval_one(0, env)?.is_truthy())
            }
        }
        "str" => {
            if arg_count == 0 {
                PyValue::Str(String::new())
            } else {
                need(1, 1, "str")?;
                let v = eval_one(0, env)?;
                PyValue::Str(format_value_dunder(&v, false, env))
            }
        }
        "repr" => {
            need(1, 1, "repr")?;
            let v = eval_one(0, env)?;
            PyValue::Str(format_value_dunder(&v, true, env))
        }
        "list" => {
            if arg_count == 0 {
                PyValue::List(Vec::new())
            } else {
                need(1, 1, "list")?;
                PyValue::List(iter_sequence(&eval_one(0, env)?))
            }
        }
        "tuple" => {
            if arg_count == 0 {
                PyValue::Tuple(Vec::new())
            } else {
                need(1, 1, "tuple")?;
                PyValue::Tuple(iter_sequence(&eval_one(0, env)?))
            }
        }
        "dict" => {
            // dict() / dict(iterable_of_pairs) / dict([(k,v), ...]).
            if arg_count == 0 {
                PyValue::Dict(Vec::new())
            } else {
                need(1, 1, "dict")?;
                let v = eval_one(0, env)?;
                let pairs = iter_sequence(&v);
                let mut out = Vec::with_capacity(pairs.len());
                for p in pairs {
                    let kv = match p {
                        PyValue::Tuple(t) | PyValue::List(t) if t.len() == 2 => {
                            (t[0].clone(), t[1].clone())
                        }
                        _ => return Err(String::from("dict: items must be (key, value) pairs")),
                    };
                    out.push(kv);
                }
                PyValue::Dict(out)
            }
        }
        "set" | "frozenset" => {
            // No first-class set type — model as a deduped list, matching
            // the existing PyValue limits.  Sufficient for the CLI use case.
            if arg_count == 0 {
                PyValue::List(Vec::new())
            } else {
                need(1, 1, fname)?;
                let items = iter_sequence(&eval_one(0, env)?);
                let mut out: Vec<PyValue> = Vec::new();
                for x in items {
                    if !out.iter().any(|y| y == &x) {
                        out.push(x);
                    }
                }
                PyValue::List(out)
            }
        }
        "bytes" => {
            if arg_count == 0 {
                PyValue::Bytes(Vec::new())
            } else {
                need(1, 1, "bytes")?;
                match eval_one(0, env)? {
                    PyValue::Int(n) => PyValue::Bytes(alloc::vec![0u8; n.max(0) as usize]),
                    PyValue::Bytes(b) => PyValue::Bytes(b),
                    PyValue::Str(s) => PyValue::Bytes(s.into_bytes()),
                    PyValue::List(l) => {
                        let mut out = Vec::with_capacity(l.len());
                        for x in l {
                            let i = x.as_int().unwrap_or(0);
                            if !(0..=255).contains(&i) {
                                return Err(String::from("bytes: int out of range 0-255"));
                            }
                            out.push(i as u8);
                        }
                        PyValue::Bytes(out)
                    }
                    other => return Err(format!("bytes: bad operand '{}'", other.type_name())),
                }
            }
        }
        "bytearray" => {
            // No mutable-bytes variant — alias to `bytes` (functional for
            // construction; in-place mutation is unsupported by this VM).
            return call_builtin("bytes", arg_content, env);
        }

        // ── containers / iteration ───────────────────────────────────────
        "len" => {
            need(1, 1, "len")?;
            let v = eval_one(0, env)?;
            // `__len__` dunder for instances takes precedence over the
            // generic "0 for unknown types" fallback.  Mirrors CPython:
            // `len(obj)` calls `obj.__len__()` and validates the result.
            if let PyValue::Instance { class_name, .. } = &v {
                if let Some((_, fdef)) = env.lookup_method(class_name, "__len__") {
                    // Stash the instance under a temp name so
                    // invoke_instance_method can bind self.
                    let tmp = format!("__len_recv_{}", env.vars.len());
                    env.set(&tmp, v.clone());
                    let r = invoke_instance_method(&tmp, &fdef, "", env)?;
                    env.vars.remove(&tmp);
                    let n = r.as_int().unwrap_or(0);
                    if n < 0 {
                        return Err(String::from("len: __len__ returned negative"));
                    }
                    return Ok(Some(PyValue::Int(n)));
                }
            }
            PyValue::Int(match v {
                PyValue::Str(s) => s.chars().count() as i32,
                PyValue::Bytes(b) => b.len() as i32,
                PyValue::List(l) => l.len() as i32,
                PyValue::Tuple(t) => t.len() as i32,
                PyValue::Dict(d) => d.len() as i32,
                PyValue::None => return Err(String::from("len: None has no length")),
                _ => 0,
            })
        }
        "range" => {
            // range(stop) / range(start, stop) / range(start, stop, step)
            if !(1..=3).contains(&arg_count) {
                return Err(format!("range: expected 1..3 args, got {arg_count}"));
            }
            let args = eval_all(env)?;
            let (start, stop, step): (i32, i32, i32) = match args.len() {
                1 => (0, args[0].as_int().unwrap_or(0), 1),
                2 => (
                    args[0].as_int().unwrap_or(0),
                    args[1].as_int().unwrap_or(0),
                    1,
                ),
                _ => (
                    args[0].as_int().unwrap_or(0),
                    args[1].as_int().unwrap_or(0),
                    args[2].as_int().unwrap_or(1),
                ),
            };
            if step == 0 {
                return Err(String::from("range: step must be non-zero"));
            }
            let mut out = Vec::new();
            let mut i = start;
            while (step > 0 && i < stop) || (step < 0 && i > stop) {
                out.push(PyValue::Int(i));
                i = i.saturating_add(step);
            }
            PyValue::List(out)
        }
        "enumerate" => {
            // enumerate(iterable, start=0)
            if !(1..=2).contains(&arg_count) {
                return Err(format!("enumerate: expected 1..2 args, got {arg_count}"));
            }
            let it = eval_one(0, env)?;
            let start = if arg_count == 2 {
                eval_one(1, env)?.as_int().unwrap_or(0)
            } else {
                0
            };
            let pairs: Vec<PyValue> = iter_sequence(&it)
                .into_iter()
                .enumerate()
                .map(|(i, x)| PyValue::Tuple(alloc::vec![PyValue::Int(start + i as i32), x]))
                .collect();
            PyValue::List(pairs)
        }
        "zip" => {
            let args = eval_all(env)?;
            if args.is_empty() {
                PyValue::List(Vec::new())
            } else {
                let lists: Vec<Vec<PyValue>> = args.iter().map(iter_sequence).collect();
                let n = lists.iter().map(alloc::vec::Vec::len).min().unwrap_or(0);
                let mut out = Vec::with_capacity(n);
                for i in 0..n {
                    let row: Vec<PyValue> = lists.iter().map(|l| l[i].clone()).collect();
                    out.push(PyValue::Tuple(row));
                }
                PyValue::List(out)
            }
        }
        "any" => {
            need(1, 1, "any")?;
            let it = eval_one(0, env)?;
            PyValue::Bool(iter_sequence(&it).iter().any(PyValue::is_truthy))
        }
        "all" => {
            need(1, 1, "all")?;
            let it = eval_one(0, env)?;
            PyValue::Bool(iter_sequence(&it).iter().all(PyValue::is_truthy))
        }
        "sorted" => {
            // sorted(iterable, reverse=False).  `key=` is not supported —
            // this VM has no first-class function objects to apply.
            if arg_count == 0 {
                return Err(String::from("sorted: missing iterable"));
            }
            let it = eval_one(0, env)?;
            let mut items = iter_sequence(&it);
            items.sort_by(compare_values);
            // Detect a literal `reverse=True` in subsequent args (very loose
            // keyword-arg support; no positional `cmp`).
            let mut reverse = false;
            for raw in arg_strs.iter().skip(1) {
                if let Some(eq) = raw.find('=') {
                    let kw = raw[..eq].trim();
                    let val = eval_expr(raw[eq + 1..].trim(), env)?;
                    if kw == "reverse" && val.is_truthy() {
                        reverse = true;
                    }
                }
            }
            if reverse {
                items.reverse();
            }
            PyValue::List(items)
        }
        "reversed" => {
            need(1, 1, "reversed")?;
            let mut items = iter_sequence(&eval_one(0, env)?);
            items.reverse();
            PyValue::List(items)
        }
        "map" | "filter" => {
            // Without first-class functions we can't faithfully apply an
            // arbitrary callable.  We return the iterable unchanged so
            // `list(map(int, ['1','2']))` does best-effort: when the first
            // arg is a known builtin name, we apply it element-wise.
            if arg_count < 2 {
                return Err(format!("{fname}: expected 2 args"));
            }
            let fn_name = arg_strs[0].trim().to_string();
            let items = iter_sequence(&eval_one(1, env)?);
            let mut out = Vec::with_capacity(items.len());
            for x in items {
                // Synthesize a call: `<fname>(<repr>)` and re-eval.  Works
                // for the common usage `map(str, xs)` / `filter(bool, xs)`.
                let arg_repr = format_value(&x, /*for_repr=*/ true);
                let synth = format!("{fn_name}({arg_repr})");
                let y = eval_expr(&synth, env)?;
                if fname == "map" {
                    out.push(y);
                } else if y.is_truthy() {
                    out.push(x);
                }
            }
            PyValue::List(out)
        }

        // ── introspection ────────────────────────────────────────────────
        "type" => {
            need(1, 1, "type")?;
            PyValue::Str(eval_one(0, env)?.type_name().to_string())
        }
        "isinstance" => {
            need(2, 2, "isinstance")?;
            let v = eval_one(0, env)?;
            // Second arg: type name as bare identifier (e.g. `int`, `str`).
            // Accept also a string literal for resilience.
            let raw = arg_strs[1].trim();
            let want = if raw.starts_with('\'') || raw.starts_with('"') {
                raw.trim_matches(|c| c == '\'' || c == '"').to_string()
            } else if raw.starts_with('(') && raw.ends_with(')') {
                // Tuple of types — match if any matches.
                let inner = &raw[1..raw.len() - 1];
                let names: Vec<String> = split_top_level_commas(inner)
                    .into_iter()
                    .map(|n| n.trim().to_string())
                    .collect();
                let mut ok = false;
                for n in &names {
                    let canonical = match n.as_str() {
                        "bool" => "bool",
                        "int" => "int",
                        "float" => "float",
                        "str" => "str",
                        "bytes" => "bytes",
                        "list" => "list",
                        "tuple" => "tuple",
                        "dict" => "dict",
                        "NoneType" | "type(None)" => "NoneType",
                        _ => n.as_str(),
                    };
                    if v.type_name() == canonical
                        || (canonical == "int" && matches!(v, PyValue::Bool(_)))
                    {
                        ok = true;
                        break;
                    }
                }
                return Ok(Some(PyValue::Bool(ok)));
            } else {
                raw.to_string()
            };
            // Python: isinstance(True, int) is True (bool subclasses int).
            let matches = v.type_name() == want || (want == "int" && matches!(v, PyValue::Bool(_)));
            PyValue::Bool(matches)
        }
        "callable" => {
            need(1, 1, "callable")?;
            PyValue::Bool(matches!(eval_one(0, env)?, PyValue::UserFunc(_)))
        }
        "id" => {
            need(1, 1, "id")?;
            // No real object identity — synthesize via hash for parity.
            PyValue::Int(hash_value(&eval_one(0, env)?).unwrap_or(0))
        }
        "hash" => {
            need(1, 1, "hash")?;
            PyValue::Int(hash_value(&eval_one(0, env)?)?)
        }

        // ── string-style ─────────────────────────────────────────────────
        "chr" => {
            need(1, 1, "chr")?;
            let i = eval_one(0, env)?.as_int().unwrap_or(0);
            if !(0..=0x10_FFFF).contains(&i) {
                return Err(String::from("chr: out of range"));
            }
            match char::from_u32(i as u32) {
                Some(c) => PyValue::Str(c.to_string()),
                None => return Err(String::from("chr: invalid code point")),
            }
        }
        "ord" => {
            need(1, 1, "ord")?;
            match eval_one(0, env)? {
                PyValue::Str(s) => {
                    let mut iter = s.chars();
                    match (iter.next(), iter.next()) {
                        (Some(c), None) => PyValue::Int(c as i32),
                        _ => return Err(String::from("ord: expected string of length 1")),
                    }
                }
                PyValue::Bytes(b) if b.len() == 1 => PyValue::Int(i32::from(b[0])),
                _ => return Err(String::from("ord: expected str/bytes of length 1")),
            }
        }
        "hex" => {
            need(1, 1, "hex")?;
            let i = eval_one(0, env)?.as_int().unwrap_or(0);
            if i < 0 {
                PyValue::Str(format!("-0x{:x}", -i64::from(i)))
            } else {
                PyValue::Str(format!("0x{i:x}"))
            }
        }
        "bin" => {
            need(1, 1, "bin")?;
            let i = eval_one(0, env)?.as_int().unwrap_or(0);
            if i < 0 {
                PyValue::Str(format!("-0b{:b}", -i64::from(i)))
            } else {
                PyValue::Str(format!("0b{i:b}"))
            }
        }
        "oct" => {
            need(1, 1, "oct")?;
            let i = eval_one(0, env)?.as_int().unwrap_or(0);
            if i < 0 {
                PyValue::Str(format!("-0o{:o}", -i64::from(i)))
            } else {
                PyValue::Str(format!("0o{i:o}"))
            }
        }
        "format" => {
            // format(value, format_spec='').  Spec is best-effort: we
            // honour `{}` style "as str", `'<N>'` width-pad with spaces,
            // and pass through anything else as `str(value)`.
            if !(1..=2).contains(&arg_count) {
                return Err(format!("format: expected 1..2 args, got {arg_count}"));
            }
            let v = eval_one(0, env)?;
            let mut s = format_value(&v, false);
            if arg_count == 2 {
                let spec = match eval_one(1, env)? {
                    PyValue::Str(s) => s,
                    _ => String::new(),
                };
                if let Ok(width) = spec.parse::<usize>() {
                    while s.len() < width {
                        s.push(' ');
                    }
                }
            }
            PyValue::Str(s)
        }
        "ascii" => {
            need(1, 1, "ascii")?;
            // Python's ascii() escapes non-ASCII chars as `\xNN` / `\uNNNN`.
            let s = format_value(&eval_one(0, env)?, true);
            let mut out = String::with_capacity(s.len());
            for c in s.chars() {
                if c.is_ascii() {
                    out.push(c);
                } else {
                    let cp = c as u32;
                    if cp <= 0xFFFF {
                        let _ = write!(out, "\\u{cp:04x}");
                    } else {
                        let _ = write!(out, "\\U{cp:08x}");
                    }
                }
            }
            PyValue::Str(out)
        }

        // ── output ───────────────────────────────────────────────────────
        // `print` is also handled at statement level; expression-form
        // returns None and is discarded by the caller.  We don't write
        // here because eval_expr has no UART; the statement form in
        // execute_block already writes correctly.
        "print" => PyValue::None,

        // ── code-as-data: eval / exec / compile ──────────────────────────
        //
        // The "code object" produced by compile() is just the source string
        // re-wrapped — this VM has no bytecode layer.  eval() and exec()
        // accept either the original string or a compile() result and
        // re-enter the interpreter through the existing eval_expr /
        // execute_script paths.  Globals/locals dict args are accepted but
        // applied in-place against the calling env (no scope isolation).
        "eval" => {
            need(1, 3, "eval")?;
            let src = match eval_one(0, env)? {
                PyValue::Str(s) => s,
                other => return Err(format!("eval: bad operand '{}'", other.type_name())),
            };
            return Ok(Some(eval_expr(&src, env)?));
        }
        "exec" => {
            need(1, 3, "exec")?;
            let src = match eval_one(0, env)? {
                PyValue::Str(s) => s,
                other => return Err(format!("exec: bad operand '{}'", other.type_name())),
            };
            // Re-enter execute_script via the discard sink.  We don't have
            // a UART here in eval_expr context — execute_script writes
            // any `print()` output, so we route it to a sink that drops
            // bytes silently.  (Statement-level `exec` still has the real
            // UART, since execute_block calls eval_expr only for the
            // expression form.)
            let mut discard = drivers::uart::Uart::new();
            execute_script(&src, env, &mut discard);
            PyValue::None
        }
        "compile" => {
            // compile(source, filename, mode) — return the source itself
            // since this VM has no bytecode.  Subsequent eval()/exec() of
            // this PyValue:Str works identically.
            if !(1..=6).contains(&arg_count) {
                return Err(format!("compile: expected 1..6 args, got {arg_count}"));
            }
            match eval_one(0, env)? {
                PyValue::Str(s) => PyValue::Str(s),
                other => return Err(format!("compile: bad operand '{}'", other.type_name())),
            }
        }

        // ── env introspection ────────────────────────────────────────────
        "globals" | "locals" | "vars" => {
            // No nested scopes in this VM, so all three return the same
            // env.vars dict.  vars() with an arg returns the instance's
            // attrs (handled below if/when classes land); without an arg
            // it aliases locals().
            if fname == "vars" && arg_count == 1 {
                let v = eval_one(0, env)?;
                if let PyValue::Instance { attrs, .. } = v {
                    let pairs = attrs
                        .into_iter()
                        .map(|(k, val)| (PyValue::Str(k), val))
                        .collect();
                    return Ok(Some(PyValue::Dict(pairs)));
                }
                // For other types, fall through to globals() semantics —
                // matches CPython's behaviour for modules.
            }
            let pairs: Vec<(PyValue, PyValue)> = env
                .vars
                .iter()
                .map(|(k, v)| (PyValue::Str(k.clone()), v.clone()))
                .collect();
            PyValue::Dict(pairs)
        }
        "dir" => {
            // dir() — names visible in the current frame (env.vars +
            // env.functions + builtin names).  dir(x) — best-effort: the
            // type's "interesting" attribute names, plus instance attrs.
            if arg_count == 0 {
                let mut names: Vec<String> = env.vars.keys().cloned().collect();
                for k in env.functions.keys() {
                    if !names.iter().any(|x| x == k) {
                        names.push(k.clone());
                    }
                }
                names.sort();
                let items = names.into_iter().map(PyValue::Str).collect();
                PyValue::List(items)
            } else if arg_count == 1 {
                let v = eval_one(0, env)?;
                let mut names: Vec<String> = match &v {
                    PyValue::Instance { attrs, class_name } => {
                        let mut n: Vec<String> = attrs.iter().map(|(k, _)| k.clone()).collect();
                        if let Some(cls) = env.classes.get(class_name) {
                            for k in cls.methods.keys() {
                                if !n.iter().any(|x| x == k) {
                                    n.push(k.clone());
                                }
                            }
                            for (k, _) in &cls.class_attrs {
                                if !n.iter().any(|x| x == k) {
                                    n.push(k.clone());
                                }
                            }
                        }
                        n
                    }
                    PyValue::Dict(pairs) => pairs
                        .iter()
                        .filter_map(|(k, _)| match k {
                            PyValue::Str(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect(),
                    PyValue::Str(_) => attribute_names_for_type("str"),
                    PyValue::List(_) => attribute_names_for_type("list"),
                    PyValue::Tuple(_) => attribute_names_for_type("tuple"),
                    PyValue::Bytes(_) => attribute_names_for_type("bytes"),
                    _ => Vec::new(),
                };
                names.sort();
                PyValue::List(names.into_iter().map(PyValue::Str).collect())
            } else {
                return Err(format!("dir: expected 0..1 args, got {arg_count}"));
            }
        }

        // ── help / __import__ ────────────────────────────────────────────
        "help" => {
            // help() / help(name) — without an interactive doc system we
            // return a constant string describing where to find docs.
            // help(builtin) returns a one-line summary for known names.
            if arg_count == 0 {
                PyValue::Str(String::from(
                    "Type help(<name>) for short docs on builtins. Standard \
                     Python doc set is not bundled in this OS image.",
                ))
            } else {
                let name = match eval_one(0, env)? {
                    PyValue::Str(s) => s,
                    PyValue::UserFunc(n) => n,
                    other => format_value(&other, false),
                };
                PyValue::Str(builtin_help_text(&name).to_string())
            }
        }
        "__import__" => {
            // Minimal: register the alias (mirroring `import` syntax) and
            // return a Module value carrying the name.  Submodules and
            // fromlist are not honoured.
            need(1, 5, "__import__")?;
            let name = match eval_one(0, env)? {
                PyValue::Str(s) => s,
                other => return Err(format!("__import__: bad operand '{}'", other.type_name())),
            };
            env.module_aliases.insert(name.clone(), name.clone());
            PyValue::Module(name)
        }

        // ── input / open ─────────────────────────────────────────────────
        "input" => {
            // No UART context in eval_expr — the only sane in-expression
            // input() impl would synchronously read a line from the
            // console, which the cooperative scheduler can't satisfy
            // here without re-entering the CLI loop.  Return an empty
            // string with a one-shot warning audit-log so scripts get
            // deterministic behaviour rather than hanging.
            crate::kernel::audit::audit_log(
                u32::MAX,
                crate::kernel::audit::AuditAction::ConfigChange,
                "py_input_at_expression_unsupported",
                crate::kernel::audit::AuditResult::Failure,
                0,
            );
            PyValue::Str(String::new())
        }
        "open" => {
            // Path traversal & length cap mirror the existing FFI gates;
            // the underlying `read_file_path` enforces the actual ACL.
            const READ_CAP: usize = 16 * 1024;

            // open(path) / open(path, mode) — read mode only.  Returns the
            // file's content directly:
            //   * mode == 'rb' (or any 'b' suffix) → PyValue::Bytes
            //   * otherwise → PyValue::Str (UTF-8 best-effort)
            // This deliberately deviates from CPython's file-object model
            // because this VM has no method-on-value dispatch yet — code
            // that was `open(p).read()` becomes simply `open(p)`.  Write
            // mode is intentionally not exposed via this expression-level
            // builtin — use `kernel::fs` syscalls instead so the audit
            // log can capture the operator + path properly.
            if !(1..=4).contains(&arg_count) {
                return Err(format!("open: expected 1..4 args, got {arg_count}"));
            }
            let path = match eval_one(0, env)? {
                PyValue::Str(s) => s,
                other => {
                    return Err(format!(
                        "open: path must be str, got '{}'",
                        other.type_name()
                    ))
                }
            };
            let mode = if arg_count >= 2 {
                match eval_one(1, env)? {
                    PyValue::Str(s) => s,
                    _ => String::from("r"),
                }
            } else {
                String::from("r")
            };
            if mode.contains('w') || mode.contains('a') || mode.contains('+') {
                return Err(String::from(
                    "open: write/append modes unsupported here — use kernel::fs",
                ));
            }
            if !crate::kernel::med_chan_svc::script_store_access(&path, Some(1))
                || !crate::kernel::fs_acl::read_allowed(&path)
            {
                return Err(format!("open: not allowed for '{path}'"));
            }
            let mut buf = [0u8; READ_CAP];
            let Ok(read) = crate::kernel::fs::read_file_path(&path, &mut buf) else {
                return Err(format!("open: read failed for '{path}'"));
            };
            if mode.contains('b') {
                PyValue::Bytes(buf[..read].to_vec())
            } else {
                match core::str::from_utf8(&buf[..read]) {
                    Ok(s) => PyValue::Str(s.to_string()),
                    Err(_) => PyValue::Bytes(buf[..read].to_vec()),
                }
            }
        }

        // ── iteration helpers ────────────────────────────────────────────
        "iter" => {
            // Build a true mutable iterator backed by `Rc<RefCell>`.  The
            // returned `PyValue::Iter` shares state across clones, so
            // `it = iter(xs); next(it); next(it)` advances correctly.
            need(1, 1, "iter")?;
            let v = eval_one(0, env)?;
            // Fast path: iter(an_existing_iter) returns the same iterator
            // (no fresh state) so passing through `iter()` is idempotent.
            if let PyValue::Iter(rc) = &v {
                return Ok(Some(PyValue::Iter(rc.clone())));
            }
            let items = iter_sequence(&v);
            let state = IterState { items, pos: 0 };
            PyValue::Iter(alloc::rc::Rc::new(core::cell::RefCell::new(state)))
        }
        "next" => {
            // next(it) / next(it, default).  When `it` is an `Iter` we
            // advance the position state; otherwise we treat any other
            // iterable as a fresh iter snapshot and return its first
            // element (one-shot — caller cannot resume).  Two-arg form
            // returns the default when the iterator is exhausted instead
            // of raising StopIteration.
            if !(1..=2).contains(&arg_count) {
                return Err(format!("next: expected 1..2 args, got {arg_count}"));
            }
            let v = eval_one(0, env)?;
            match v {
                PyValue::Iter(state) => {
                    let mut s = state.borrow_mut();
                    if s.pos < s.items.len() {
                        let item = s.items[s.pos].clone();
                        s.pos += 1;
                        item
                    } else if arg_count == 2 {
                        drop(s);
                        eval_one(1, env)?
                    } else {
                        return Err(String::from("StopIteration"));
                    }
                }
                other => {
                    // Non-iterator: best-effort first-element snapshot.
                    // Same behaviour as the previous implementation; the
                    // caller can convert to an Iter explicitly via
                    // `iter()` for resumable semantics.
                    let items = iter_sequence(&other);
                    if let Some(first) = items.into_iter().next() {
                        first
                    } else if arg_count == 2 {
                        eval_one(1, env)?
                    } else {
                        return Err(String::from("StopIteration"));
                    }
                }
            }
        }
        "slice" => {
            // slice(stop) / slice(start, stop) / slice(start, stop, step).
            // Returns a Tuple — there is no first-class slice variant in
            // this VM, but Tuple-of-three is what subscript handlers in
            // `cli.rs` already accept for slice operands.
            if !(1..=3).contains(&arg_count) {
                return Err(format!("slice: expected 1..3 args, got {arg_count}"));
            }
            let args = eval_all(env)?;
            let (start, stop, step) = match args.len() {
                1 => (PyValue::None, args[0].clone(), PyValue::None),
                2 => (args[0].clone(), args[1].clone(), PyValue::None),
                _ => (args[0].clone(), args[1].clone(), args[2].clone()),
            };
            PyValue::Tuple(alloc::vec![start, stop, step])
        }
        "memoryview" => {
            // No mutable memory-view variant — alias to bytes() for the
            // immutable read-only use case.  Mutating memoryview is a
            // non-feature here; document and move on.
            need(1, 1, "memoryview")?;
            match eval_one(0, env)? {
                PyValue::Bytes(b) => PyValue::Bytes(b),
                PyValue::Str(s) => PyValue::Bytes(s.into_bytes()),
                other => return Err(format!("memoryview: bad operand '{}'", other.type_name())),
            }
        }
        "complex" => {
            // No first-class complex variant — return a 2-tuple
            // (real, imag).  `complex(real)` defaults imag to 0.
            if !(0..=2).contains(&arg_count) {
                return Err(format!("complex: expected 0..2 args, got {arg_count}"));
            }
            let real = if arg_count >= 1 {
                eval_one(0, env)?.as_float().unwrap_or(0.0)
            } else {
                0.0
            };
            let imag = if arg_count >= 2 {
                eval_one(1, env)?.as_float().unwrap_or(0.0)
            } else {
                0.0
            };
            PyValue::Tuple(alloc::vec![PyValue::Float(real), PyValue::Float(imag)])
        }

        // ── exception types — accepted as identifiers in `except` paths ──
        "Exception"
        | "ValueError"
        | "TypeError"
        | "KeyError"
        | "IndexError"
        | "StopIteration"
        | "ZeroDivisionError"
        | "AttributeError"
        | "NameError"
        | "RuntimeError"
        | "OSError"
        | "IOError"
        | "NotImplementedError"
        | "ArithmeticError"
        | "OverflowError"
        | "FloatingPointError" => {
            // These are normally type objects.  In this VM we treat them
            // as marker strings — `raise X(msg)` becomes `Err("X: msg")`
            // at the execute_block level, and `except X:` matches the
            // prefix.  Returning the name lets `print(ValueError)` show
            // something useful.
            PyValue::Str(fname.to_string())
        }

        _ => return Ok(None),
    };
    Ok(Some(result))
}

/// Per-type attribute-name list for `dir(x)`.  Strings, lists, tuples and
/// bytes all share a similar set of methods — we expose only the names
/// the interpreter actually understands.  Methods that aren't in this
/// list cannot be dispatched anyway, so leaving them out matches behaviour.
#[cfg(not(feature = "micropython"))]
fn attribute_names_for_type(name: &str) -> Vec<String> {
    let names: &[&str] = match name {
        "str" => &[
            "upper",
            "lower",
            "strip",
            "split",
            "join",
            "replace",
            "startswith",
            "endswith",
            "find",
            "count",
            "encode",
            "format",
        ],
        "list" => &[
            "append", "extend", "pop", "insert", "remove", "index", "count", "sort", "reverse",
            "copy",
        ],
        "tuple" => &["count", "index"],
        "bytes" => &["decode", "hex", "find", "count", "startswith", "endswith"],
        "dict" => &[
            "keys", "values", "items", "get", "pop", "update", "clear", "copy",
        ],
        _ => &[],
    };
    names
        .iter()
        .map(alloc::string::ToString::to_string)
        .collect()
}

/// Short one-line help text for the most-commonly-used builtins.  Any
/// name not listed here returns a generic fallback message.
#[cfg(not(feature = "micropython"))]
fn builtin_help_text(name: &str) -> &'static str {
    match name {
        "abs" => "abs(x) — absolute value of a number.",
        "all" => "all(iterable) — True if every element is truthy (or empty).",
        "any" => "any(iterable) — True if at least one element is truthy.",
        "ascii" => "ascii(x) — printable str with non-ASCII chars escaped.",
        "bin" => "bin(int) — binary representation, '0b' prefix.",
        "bool" => "bool(x) — Python truthiness as True/False.",
        "bytes" => "bytes(x) — bytes from int (zero-fill), str (utf-8), or list of ints.",
        "chr" => "chr(int) — single-char str at the given Unicode code point.",
        "compile" => {
            "compile(src, filename, mode) — returns a code object (this VM: the source string)."
        }
        "complex" => "complex(real, imag=0.0) — complex number (this VM: 2-tuple).",
        "dict" => "dict() / dict(pairs) — mapping; pairs is iterable of 2-elem sequences.",
        "dir" => "dir() / dir(obj) — names in the current scope or attributes of obj.",
        "divmod" => "divmod(a, b) — (a//b, a%b).",
        "enumerate" => "enumerate(iter, start=0) — list of (i, item) pairs.",
        "eval" => "eval(expr) — evaluate a Python expression in the current env.",
        "exec" => {
            "exec(stmts) — execute statements; output goes to a discard sink in this context."
        }
        "filter" => "filter(fn, iter) — items of iter for which fn(item) is truthy.",
        "float" => "float(x) — convert to float.",
        "format" => "format(value, spec='') — format value using the format spec.",
        "globals" => "globals() — dict view of the current top-level vars.",
        "hash" => "hash(x) — FNV-1a hash. Lists/dicts are unhashable.",
        "help" => "help(name) — short doc for a builtin.",
        "hex" => "hex(int) — hex representation, '0x' prefix.",
        "id" => "id(x) — synthetic identity (FNV-1a hash) for this VM.",
        "input" => "input(prompt) — interactive input. Not available in expression context.",
        "int" => "int() / int(x) / int(s, base) — parse / convert to int.",
        "isinstance" => "isinstance(x, T) — T is a name or tuple of names.",
        "iter" => "iter(x) — list materialisation of the iterable.",
        "len" => "len(x) — number of items.",
        "list" => "list() / list(x) — empty list or list copy of an iterable.",
        "map" => "map(fn, iter) — apply fn name to each item (best-effort dispatch).",
        "max" => "max(iter) / max(a, b, ...) — largest item.",
        "memoryview" => "memoryview(b) — read-only view (this VM: alias of bytes).",
        "min" => "min(iter) / min(a, b, ...) — smallest item.",
        "next" => "next(it, default) — first item; default if iterable is empty.",
        "oct" => "oct(int) — octal representation, '0o' prefix.",
        "open" => "open(path, mode='r') — return file content as str/bytes; read-only here.",
        "ord" => "ord(c) — code point of a 1-char str/bytes.",
        "pow" => "pow(b, e) / pow(b, e, mod) — exponentiation, optionally modular.",
        "print" => "print(*args) — write to console.",
        "range" => "range(stop) / range(start, stop, step) — list of integers.",
        "repr" => "repr(x) — Python-syntax representation.",
        "reversed" => "reversed(seq) — reversed list.",
        "round" => "round(x, n=0) — round to n digits.",
        "set" | "frozenset" => "set(x) — deduped list (no first-class set type here).",
        "slice" => "slice(start, stop, step) — slice descriptor (this VM: 3-tuple).",
        "sorted" => "sorted(iter, reverse=False) — sorted list.",
        "str" => "str() / str(x) — empty str or str(x).",
        "sum" => "sum(iter, start=0) — sum of elements.",
        "tuple" => "tuple() / tuple(x) — immutable sequence.",
        "type" => "type(x) — type name as a string.",
        "vars" => "vars() / vars(obj) — globals or instance attrs.",
        "zip" => "zip(*iters) — list of tuples zipping the inputs.",
        "__import__" => "__import__(name) — register a module alias and return a Module value.",
        _ => "no help available — try 'dir()' to see what's in scope.",
    }
}

/// Resolve a `super().method(...)` call inside a currently-executing
/// method body.  Reads the `__super_class__` and `__super_self__` env
/// markers (installed by `invoke_instance_method` for the duration of
/// the call) and looks up `method` starting *after* the current class
/// in the receiver's MRO.  Returns `None` when not inside a method
/// (`super()` is invalid in that case).
#[cfg(not(feature = "micropython"))]
fn dispatch_super_call(
    method: &str,
    arg_content: &str,
    env: &mut PythonEnv,
) -> Option<Result<PyValue, String>> {
    let from_class = match env.vars.get("__super_class__") {
        Some(PyValue::Str(s)) => s.clone(),
        _ => return None,
    };
    let receiver_var = match env.vars.get("__super_self__") {
        Some(PyValue::Str(s)) => s.clone(),
        _ => return None,
    };
    let instance_class = match env.vars.get(&receiver_var) {
        Some(PyValue::Instance { class_name, .. }) => class_name.clone(),
        _ => return None,
    };
    let (owner, fdef) = env.lookup_method_after(&instance_class, &from_class, method)?;
    Some(invoke_instance_method_owned(
        &receiver_var,
        &fdef,
        arg_content,
        env,
        Some(owner),
    ))
}

/// Invoke an instance method.  `receiver_var` is the env-variable name
/// holding the `Instance` value (so we can write any `self.x = ...`
/// mutations back to the *original* variable).  The method body runs in
/// the same env with `self` bound to the receiver — there are no nested
/// scopes here, so other locals are visible too.  Caller-side variables
/// shadowed by argument names are saved + restored across the call.
///
/// Honours `FuncDef::kind`:
///   * `Regular` — first param is `self`, bound to the receiver.
///   * `ClassMethod` — first param is `cls`, bound to a `Module(class_name)`
///     so the body can do `cls()` to construct.  Mutations to `cls` are
///     not propagated.
///   * `StaticMethod` — no implicit first param; call-site args map 1:1
///     to formal args.
///   * `Property` — no call-site args; entire formal arg list is `(self,)`.
///
/// Generator bodies (`is_generator == true`) collect every `yield expr`
/// value into a hidden `__yielded__` list in env.vars, which we promote
/// to the return value.  This is the eager-generator strategy — see
/// `execute_block`'s `yield` handler.
///
/// Any user-decorator chain (`func_def.decorators`) is applied to the
/// final return value as `dec(result)`, in reverse textual order so
/// `@a\n@b\ndef f` becomes `a(b(f()))`.
#[cfg(not(feature = "micropython"))]
fn invoke_instance_method(
    receiver_var: &str,
    func_def: &FuncDef,
    arg_content: &str,
    env: &mut PythonEnv,
) -> Result<PyValue, String> {
    invoke_instance_method_owned(receiver_var, func_def, arg_content, env, None)
}

/// Variant of [`invoke_instance_method`] that records the *owning* class
/// of `func_def` — the class whose body the method was defined in, which
/// may differ from the receiver's runtime class when the method is
/// inherited.  super()-from-inside-this-method then skips ahead from
/// `owner_class` (not the receiver's class) so the standard `CPython`
/// MRO-based super behaviour holds.
#[cfg(not(feature = "micropython"))]
fn invoke_instance_method_owned(
    receiver_var: &str,
    func_def: &FuncDef,
    arg_content: &str,
    env: &mut PythonEnv,
    owner_class: Option<String>,
) -> Result<PyValue, String> {
    let arg_strs = split_top_level_commas(arg_content);
    let arg_count_call = arg_strs.len();
    let formal_args = &func_def.args;

    let mut shadowed: Vec<(String, Option<PyValue>)> = Vec::new();

    // Set up first-parameter binding by FuncKind.
    match func_def.kind {
        FuncKind::Regular | FuncKind::Property => {
            if formal_args.is_empty() {
                return Err(String::from("method definition missing 'self' parameter"));
            }
            let self_param = &formal_args[0];
            let receiver_value = env.vars.get(receiver_var).cloned().unwrap_or(PyValue::None);
            shadowed.push((self_param.clone(), env.vars.get(self_param).cloned()));
            env.set(self_param, receiver_value);
        }
        FuncKind::ClassMethod => {
            if formal_args.is_empty() {
                return Err(String::from(
                    "@classmethod definition missing 'cls' parameter",
                ));
            }
            let cls_param = &formal_args[0];
            // Resolve the receiver's class — when the receiver is itself
            // a class-name marker (called as `Foo.method()`), use that
            // name; for instance dispatch, use Instance::class_name.
            let class_name = match env.vars.get(receiver_var) {
                Some(PyValue::Instance { class_name, .. }) => class_name.clone(),
                Some(PyValue::Module(n)) => n.clone(),
                Some(PyValue::UserFunc(n)) if env.classes.contains_key(n) => n.clone(),
                _ => receiver_var.to_string(),
            };
            shadowed.push((cls_param.clone(), env.vars.get(cls_param).cloned()));
            env.set(cls_param, PyValue::Module(class_name));
        }
        FuncKind::StaticMethod => {
            // No implicit first arg.  Call-site args bind 1:1 to formal
            // args (validated below).
        }
    }

    // Bind remaining params from call-site args.
    let other_params: &[String] = match func_def.kind {
        FuncKind::StaticMethod => formal_args.as_slice(),
        _ => &formal_args[1..],
    };
    if other_params.len() != arg_count_call {
        return Err(format!(
            "method expected {} args (excl. implicit), got {}",
            other_params.len(),
            arg_count_call,
        ));
    }
    for (i, name) in other_params.iter().enumerate() {
        let prior = env.vars.get(name).cloned();
        shadowed.push((name.clone(), prior));
        let v = eval_expr(&arg_strs[i], env)?;
        env.set(name, v);
    }

    // Generator setup: install / save the per-call yield buffer.
    let prior_yields = env.vars.get("__yielded__").cloned();
    if func_def.is_generator {
        env.vars
            .insert("__yielded__".to_string(), PyValue::List(Vec::new()));
    }

    // super() context: stash the *defining* class (the one whose method
    // body is currently executing) and the receiver-variable name.  The
    // body's `super().method(...)` call reads these to compute the
    // skip-ahead in the receiver's MRO.  We use the receiver instance's
    // class as the defining class when the dispatcher wasn't told
    // otherwise — for plain `obj.method()` calls that's correct.  For
    // `super().method()` calls inside a method, the caller will have
    // already installed `__super_class__` to the parent owner; we take
    // care to *not* clobber it here when the kind permits inheritance.
    let prior_super_class = env.vars.get("__super_class__").cloned();
    let prior_super_self = env.vars.get("__super_self__").cloned();
    // Establish defining class for super() skipping.  Prefer the
    // explicit `owner_class` (set by the dispatcher when it found the
    // method via `lookup_method`/`lookup_method_after`); otherwise fall
    // back to the receiver instance's class — correct for non-inherited
    // methods, harmlessly equal to the owner for them.
    let defining_class: Option<String> = owner_class.or_else(|| match env.vars.get(receiver_var) {
        Some(PyValue::Instance { class_name, .. }) => Some(class_name.clone()),
        Some(PyValue::Module(n)) => Some(n.clone()),
        _ => None,
    });
    if let Some(c) = defining_class {
        env.vars
            .insert("__super_class__".to_string(), PyValue::Str(c));
        env.vars.insert(
            "__super_self__".to_string(),
            PyValue::Str(receiver_var.to_string()),
        );
    }

    // Run body via execute_block.
    let body_refs: Vec<&str> = func_def
        .lines
        .iter()
        .map(alloc::string::String::as_str)
        .collect();
    let mut line_idx = 0;
    let mut sink = drivers::uart::Uart::new();
    let raw_result = execute_block(&body_refs, &mut line_idx, 0, env, &mut sink)?;

    // Restore super() context.
    match prior_super_class {
        Some(v) => {
            env.vars.insert("__super_class__".to_string(), v);
        }
        None => {
            env.vars.remove("__super_class__");
        }
    }
    match prior_super_self {
        Some(v) => {
            env.vars.insert("__super_self__".to_string(), v);
        }
        None => {
            env.vars.remove("__super_self__");
        }
    }

    // Propagate `self.x = ...` mutations back to the receiver — only for
    // Regular and Property kinds (classmethod's `cls` and staticmethod
    // have no receiver-binding contract).
    if matches!(func_def.kind, FuncKind::Regular | FuncKind::Property) {
        let self_param = &formal_args[0];
        if let Some(updated) = env.vars.get(self_param).cloned() {
            env.vars.insert(receiver_var.to_string(), updated);
        }
    }

    // Generator: harvest the yield buffer; restore the outer one.
    let mut return_value = if func_def.is_generator {
        let collected = env
            .vars
            .remove("__yielded__")
            .unwrap_or(PyValue::List(Vec::new()));
        if let Some(prev) = prior_yields {
            env.vars.insert("__yielded__".to_string(), prev);
        }
        collected
    } else {
        if let Some(prev) = prior_yields {
            env.vars.insert("__yielded__".to_string(), prev);
        }
        raw_result.unwrap_or(PyValue::None)
    };

    // Restore shadowed vars.
    for (name, prior) in shadowed.into_iter().rev() {
        match prior {
            Some(v) => {
                env.vars.insert(name, v);
            }
            None => {
                env.vars.remove(&name);
            }
        }
    }

    // Apply user decorators in reverse order: @a @b def f → a(b(f())).
    for dec in func_def.decorators.iter().rev() {
        let synth = format!("{}({})", dec, format_value(&return_value, true));
        return_value = eval_expr(&synth, env)?;
    }

    Ok(return_value)
}

/// Free-function invocation, mirroring `invoke_instance_method` but
/// without a receiver.  Supports the same generator (`is_generator`) and
/// decorator (`func_def.decorators`) semantics as method calls — so a
/// top-level `def gen(): yield 1; yield 2` returns a List, and
/// `@my_decorator def f(): ...` correctly applies `my_decorator` at call
/// time.  Free functions cannot be classmethod / staticmethod / property —
/// those decorators only make sense inside a class body — but we accept
/// them silently here for shell-friendly behaviour.
#[cfg(not(feature = "micropython"))]
fn invoke_user_function(
    func_def: &FuncDef,
    arg_content: &str,
    env: &mut PythonEnv,
) -> Result<PyValue, String> {
    let arg_strs = split_top_level_commas(arg_content);
    if arg_strs.len() != func_def.args.len() {
        return Err(format!(
            "function expected {} args, got {}",
            func_def.args.len(),
            arg_strs.len()
        ));
    }
    // Pre-evaluate args in caller's scope (Python's left-to-right rule).
    let mut evaluated: Vec<PyValue> = Vec::with_capacity(arg_strs.len());
    for s in &arg_strs {
        evaluated.push(eval_expr(s, env)?);
    }
    // Save shadowed bindings, install args.
    let mut shadowed: Vec<(String, Option<PyValue>)> = Vec::new();
    for (name, val) in func_def.args.iter().zip(evaluated) {
        shadowed.push((name.clone(), env.vars.get(name).cloned()));
        env.set(name, val);
    }
    let prior_yields = env.vars.get("__yielded__").cloned();
    if func_def.is_generator {
        env.vars
            .insert("__yielded__".to_string(), PyValue::List(Vec::new()));
    }
    let body_refs: Vec<&str> = func_def
        .lines
        .iter()
        .map(alloc::string::String::as_str)
        .collect();
    let mut line_idx = 0;
    let mut sink = drivers::uart::Uart::new();
    let raw_result = execute_block(&body_refs, &mut line_idx, 0, env, &mut sink)?;
    let mut return_value = if func_def.is_generator {
        let collected = env
            .vars
            .remove("__yielded__")
            .unwrap_or(PyValue::List(Vec::new()));
        if let Some(prev) = prior_yields {
            env.vars.insert("__yielded__".to_string(), prev);
        }
        collected
    } else {
        if let Some(prev) = prior_yields {
            env.vars.insert("__yielded__".to_string(), prev);
        }
        raw_result.unwrap_or(PyValue::None)
    };
    for (name, prior) in shadowed.into_iter().rev() {
        match prior {
            Some(v) => {
                env.vars.insert(name, v);
            }
            None => {
                env.vars.remove(&name);
            }
        }
    }
    for dec in func_def.decorators.iter().rev() {
        let synth = format!("{}({})", dec, format_value(&return_value, true));
        return_value = eval_expr(&synth, env)?;
    }
    Ok(return_value)
}

/// Helper for `min` / `max`.  Accepts either a single iterable or 2+
/// scalar args (Python's two calling conventions).
#[cfg(not(feature = "micropython"))]
fn builtin_min_max(
    arg_strs: &[String],
    env: &mut PythonEnv,
    pick_min: bool,
) -> Result<PyValue, String> {
    if arg_strs.is_empty() {
        return Err(String::from(if pick_min { "min" } else { "max" }));
    }
    let cmp = |a: &PyValue, b: &PyValue| -> bool {
        let ord = compare_values(a, b);
        if pick_min {
            ord == core::cmp::Ordering::Less
        } else {
            ord == core::cmp::Ordering::Greater
        }
    };
    let candidates: Vec<PyValue> = if arg_strs.len() == 1 {
        let it = eval_expr(&arg_strs[0], env)?;
        iter_sequence(&it)
    } else {
        let mut v = Vec::with_capacity(arg_strs.len());
        for s in arg_strs {
            v.push(eval_expr(s, env)?);
        }
        v
    };
    let mut iter = candidates.into_iter();
    let Some(mut best) = iter.next() else {
        return Err(String::from(if pick_min {
            "min: empty"
        } else {
            "max: empty"
        }));
    };
    for x in iter {
        if cmp(&x, &best) {
            best = x;
        }
    }
    Ok(best)
}

#[cfg(not(feature = "micropython"))]
fn eval_expr(expr: &str, env: &mut PythonEnv) -> Result<PyValue, String> {
    let t = expr.trim();
    // Constants first — Python's True/False/None are reserved names.
    match t {
        "True" => return Ok(PyValue::Bool(true)),
        "False" => return Ok(PyValue::Bool(false)),
        "None" => return Ok(PyValue::None),
        _ => {}
    }
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        // Strip exactly one quote pair; preserve interior content verbatim.
        // (Escape-sequence handling is intentionally minimal — the CLI
        // primarily ingests raw user text.)
        return Ok(PyValue::Str(t[1..t.len() - 1].to_string()));
    }
    if let Ok(i) = t.parse::<i32>() {
        return Ok(PyValue::Int(i));
    }
    if let Ok(f) = t.parse::<f32>() {
        return Ok(PyValue::Float(f));
    }

    // List literal [a, b, c, ...]
    if t.starts_with('[') && t.ends_with(']') {
        let inner = t[1..t.len() - 1].trim();
        let items = if inner.is_empty() {
            Vec::new()
        } else {
            split_top_level_commas(inner)
                .iter()
                .map(|s| eval_expr(s.trim(), env).unwrap_or(PyValue::None))
                .collect()
        };
        return Ok(PyValue::List(items));
    }

    // Tuple literal (a, b, c) — must have at least one comma at top level
    // to distinguish from parenthesised expressions like `(1 + 2)`.
    if t.starts_with('(') && t.ends_with(')') {
        let inner = t[1..t.len() - 1].trim();
        let parts = split_top_level_commas(inner);
        if parts.len() > 1 || (parts.len() == 1 && inner.ends_with(',')) {
            let items: Vec<PyValue> = parts
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| eval_expr(s, env).unwrap_or(PyValue::None))
                .collect();
            return Ok(PyValue::Tuple(items));
        }
        if inner.is_empty() {
            return Ok(PyValue::Tuple(Vec::new()));
        }
        // Single parenthesised expression — recurse.
        return eval_expr(inner, env);
    }

    // Dict literal {k: v, ...}
    if t.starts_with('{') && t.ends_with('}') {
        let inner = t[1..t.len() - 1].trim();
        if inner.is_empty() {
            return Ok(PyValue::Dict(Vec::new()));
        }
        let parts = split_top_level_commas(inner);
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            let colon = part.find(':');
            match colon {
                Some(idx) => {
                    let k = eval_expr(part[..idx].trim(), env)?;
                    let v = eval_expr(part[idx + 1..].trim(), env)?;
                    out.push((k, v));
                }
                None => return Err(format!("dict literal: missing ':' in '{part}'")),
            }
        }
        return Ok(PyValue::Dict(out));
    }

    // Function calls
    if let Some(idx) = t.find('(') {
        if t.ends_with(')') {
            let fname = t[..idx].trim();
            let arg_content = &t[idx + 1..t.len() - 1];

            // Dotted call: could be a module call, an instance method
            // dispatch, a `self.method(...)` from inside a class body,
            // or a `super().method(...)` skip-ahead dispatch.
            if let Some(dot) = fname.find('.') {
                let receiver = &fname[..dot];
                let method = &fname[dot + 1..];

                // super().method(args) — receiver is the literal `super()`.
                // Defer to dispatch_super_call which reads the
                // __super_class__ / __super_self__ markers installed by
                // the enclosing method invocation and walks the MRO from
                // the next class onwards.
                if receiver.trim() == "super()" {
                    if let Some(r) = dispatch_super_call(method, arg_content, env) {
                        return r;
                    }
                    return Err(String::from("super() outside of method"));
                }

                // Instance-method dispatch: receiver resolves to a
                // PyValue::Instance.  Look up the method walking the
                // class hierarchy, bind `self`, run the body, and propagate
                // any mutations back to the receiver variable.
                if let Some(PyValue::Instance { class_name, .. }) = env.vars.get(receiver).cloned()
                {
                    if let Some((owner, func_def)) = env.lookup_method(&class_name, method) {
                        return invoke_instance_method_owned(
                            receiver,
                            &func_def,
                            arg_content,
                            env,
                            Some(owner),
                        );
                    }
                    return Err(format!(
                        "AttributeError: '{class_name}' object has no attribute '{method}'"
                    ));
                }

                // Module-style: np.array(...), numpy.zeros(...)
                let mod_name = env
                    .module_aliases
                    .get(receiver)
                    .cloned()
                    .unwrap_or_else(|| receiver.to_string());
                if mod_name == "numpy" || mod_name == "np" {
                    return eval_numpy_call(method, arg_content, env);
                }
                // Unknown receiver — fall through to None
                return Ok(PyValue::None);
            }

            // Centralised builtin dispatch.  Returns `Some(value)` on a
            // hit; `None` falls through to user-function lookup.
            if let Some(v) = call_builtin(fname, arg_content, env)? {
                return Ok(v);
            }

            // Class constructor: `Foo(...)` for a registered class.
            // Build a fresh instance, invoke `__init__` if defined, and
            // return the (possibly populated) instance.
            if env.classes.contains_key(fname) {
                let inst = PyValue::Instance {
                    class_name: fname.to_string(),
                    attrs: Vec::new(),
                };
                // Stash under a temporary name so invoke_instance_method
                // can mutate via the env.  The name is unique per call to
                // avoid clobbering nested constructors.
                let tmp_name = format!("__ctor_{}_{}", fname, env.vars.len());
                env.set(&tmp_name, inst);
                if let Some((owner, func_def)) = env.lookup_method(fname, "__init__") {
                    let _ = invoke_instance_method_owned(
                        &tmp_name,
                        &func_def,
                        arg_content,
                        env,
                        Some(owner),
                    )?;
                }
                let result = env.vars.get(&tmp_name).cloned().unwrap_or(PyValue::None);
                env.vars.remove(&tmp_name);
                return Ok(result);
            }

            // Callable-instance dispatch via `__call__`: when `fname`
            // resolves to an `Instance` value (rather than a function),
            // look for `__call__` on the class hierarchy and invoke it.
            // This makes `obj()` Just Work for any class that defines
            // `def __call__(self, ...)`.
            if let Some(PyValue::Instance { class_name, .. }) = env.vars.get(fname).cloned() {
                if let Some((_owner, fdef)) = env.lookup_method(&class_name, "__call__") {
                    return invoke_instance_method(fname, &fdef, arg_content, env);
                }
            }

            if let Some(func_def) = env.functions.get(fname).cloned() {
                return invoke_user_function(&func_def, arg_content, env);
            }
        }
    }

    // Attribute read: `receiver.attr` (no call parens).  Resolves on
    // Instance attrs, falling back to class-level attrs along the
    // inheritance chain.  Module receivers are passed through as Module
    // values; numpy attribute reads return None (no constants in this VM).
    // 2026-10-29 (IEC 62304 §5.5.2): the if-let + if nesting stays split —
    // merging needs if-let chains (edition 2024); the crate is on 2021.
    #[allow(clippy::collapsible_match)]
    if let Some(dot) = t.find('.') {
        if !t.contains('(') {
            let receiver = t[..dot].trim();
            let attr = t[dot + 1..].trim();
            if let Some(val) = env.vars.get(receiver).cloned() {
                if let PyValue::Instance { class_name, attrs } = val {
                    for (k, v) in &attrs {
                        if k == attr {
                            return Ok(v.clone());
                        }
                    }
                    // @property auto-call: look the name up as a method
                    // first; if it's marked Property, invoke it with no
                    // call-site args and return the result.
                    if let Some((_owner, fdef)) = env.lookup_method(&class_name, attr) {
                        if fdef.kind == FuncKind::Property {
                            return invoke_instance_method(receiver, &fdef, "", env);
                        }
                    }
                    // Walk MRO for a class-level attribute.
                    let mro: Vec<String> = env
                        .classes
                        .get(&class_name)
                        .map_or_else(|| alloc::vec![class_name.clone()], |c| c.mro.clone());
                    for cn in &mro {
                        if let Some(cls) = env.classes.get(cn) {
                            for (k, v) in &cls.class_attrs {
                                if k == attr {
                                    return Ok(v.clone());
                                }
                            }
                        }
                    }
                    // Dunder fallback: __getattr__(self, name).
                    if let Some((_owner, fdef)) = env.lookup_method(&class_name, "__getattr__") {
                        let arg_repr = format!("'{attr}'");
                        return invoke_instance_method(receiver, &fdef, &arg_repr, env);
                    }
                    return Err(format!("AttributeError: object has no attribute '{attr}'"));
                }
            }
        }
    }

    if let Some(v) = env.get(t) {
        return Ok(v);
    }

    Ok(PyValue::None)
}
