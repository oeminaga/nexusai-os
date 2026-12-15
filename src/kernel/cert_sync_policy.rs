//! Online trust-bundle check-in policy (`cert sync`, Plan D Task 2,
//! 2026-11-26) — pure leaf, host-tested in `tests/real_modules.rs`.
//!
//! Decides WHAT to ask the certificate service, HOW to read its answer and
//! WHEN to ask again; `cert_bundle_svc` owns the I/O (mTLS GET through
//! `https_client`, then the one acceptance path `accept_bytes`).  Nothing
//! here trusts the network: the HTTP status only says which kind of answer
//! arrived, and a `Bundle` is just bytes until `nxcert_bundle::verify`
//! accepts them (spec call 2 — the bundle signature is the trust).
//!
//! Server contract (Plan C, `server/certsvc/src/board_api.rs`):
//! `GET /v1/boards/self/bundle?after=<seq>` → 200 NXCB bytes, 204 when
//! `after` is the latest seq, 400 malformed / ahead, 403 unknown, inactive
//! or retired identity, 404 no bundle yet, 503 unavailable.  A REVOKED
//! board is refused in the TLS handshake (`certificate_revoked`), which the
//! kernel client sees as a closed connection — a transport failure, never
//! a status here.
//!
//! Schedule (plan "Global Constraints"): one attempt at boot once the
//! network has an address, then every 6 h; a failure retries after 1 min,
//! doubling to a 6 h cap, so a dead service costs at most one attempt per
//! 6 h and never a busy loop.  Times are MONOTONIC seconds (uptime), never
//! the wall clock, which a bundle itself may move (clock floor).

use alloc::string::String;

/// Regular check-in period (6 h).
pub const PERIOD_SECS: u64 = 6 * 60 * 60;
/// First retry delay after a failure (1 min).
pub const BACKOFF_START_SECS: u64 = 60;
/// Back-off ceiling — never wait longer than the regular period.
pub const BACKOFF_CAP_SECS: u64 = PERIOD_SECS;

/// `https_client` poll-count ceilings for a check-in (Plan D Task 4 e2e,
/// 2026-11-26).  The fetch passed 2000 / 5000 polls, which end the handshake
/// after ~3 s and a response wait after a few seconds of SPIN iterations —
/// far below the documented 10 s handshake / 30 s response deadlines and the
/// 45 s operator budget, so a slow but healthy service failed as
/// `tls-handshake` / `closed-no-response`, and an operator Ctrl-C on a
/// stalled service never got the chance to land.  Like `llm_remote`, the
/// ceilings are set so high that the wall-clock deadlines and the budget
/// (`cert_bundle_svc` progress callback) are what bound an attempt.
pub const HANDSHAKE_MAX_POLLS: usize = 30_000_000;
pub const RESPONSE_IDLE_MAX_POLLS: usize = 60_000_000;

/// Request target for "anything newer than `after_seq`".  The seq is a
/// decimal u64 — no operator text reaches the path.
pub fn request_path(after_seq: u64) -> String {
    alloc::format!("/v1/boards/self/bundle?after={after_seq}")
}

/// What kind of answer the service gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 200 with a non-empty body: candidate bundle bytes (still unverified).
    Bundle,
    /// 204: the stored seq is the latest.
    UpToDate,
    /// 404: the service has no bundle for this board yet.
    NotYet,
    /// 403: the service does not accept this board identity.
    Refused,
    /// 400: the service rejected the request (e.g. our seq is ahead).
    BadRequest,
    /// 5xx: the service is temporarily unavailable.
    Unavailable,
    /// Anything else, incl. 3xx (redirects are never followed), a 200
    /// without a body and a 204 WITH one.
    Unexpected,
}

impl Outcome {
    /// Whether the answer counts against the back-off.  "Nothing new" (204)
    /// and "nothing yet" (404) are healthy check-ins; a 200 is decided by
    /// the acceptance path, not here (`Bundle` is reported as not-failed
    /// and the service calls `on_failure` itself when verify refuses it).
    pub const fn is_failure(self) -> bool {
        !matches!(self, Self::Bundle | Self::UpToDate | Self::NotYet)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Bundle => "bundle",
            Self::UpToDate => "up-to-date",
            Self::NotYet => "no-bundle-yet",
            Self::Refused => "server-refused-403",
            Self::BadRequest => "bad-request-400",
            Self::Unavailable => "unavailable-5xx",
            Self::Unexpected => "unexpected-status",
        }
    }
}

/// Classify an HTTP answer.  `body_len` is what arrived after the response
/// cap (`https_client` already cut off anything over `MAX_FILE`).
pub const fn classify(status: u16, body_len: usize) -> Outcome {
    match status {
        200 if body_len > 0 => Outcome::Bundle,
        204 if body_len == 0 => Outcome::UpToDate,
        404 => Outcome::NotYet,
        403 => Outcome::Refused,
        400 => Outcome::BadRequest,
        500..=599 => Outcome::Unavailable,
        _ => Outcome::Unexpected,
    }
}

/// Check-in timetable.  `next_at == None` means "boot attempt pending".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    next_at: Option<u64>,
    backoff_secs: u64,
}

impl Default for Schedule {
    fn default() -> Self {
        Self::new()
    }
}

impl Schedule {
    pub const fn new() -> Self {
        Self {
            next_at: None,
            backoff_secs: BACKOFF_START_SECS,
        }
    }

    /// Monotonic second of the next attempt; `None` = the boot attempt,
    /// which waits only for an address.
    pub const fn next_due(&self) -> Option<u64> {
        self.next_at
    }

    /// Whether an attempt should start now.  Without an address nothing is
    /// due — not even an overdue retry — so a link that is down neither
    /// burns the back-off nor spins the main loop on DNS/TCP failures.
    pub fn is_due(&self, now_s: u64, has_address: bool) -> bool {
        has_address && self.next_at.is_none_or(|at| now_s >= at)
    }

    /// A healthy check-in (installed, up to date, not yet): back to the
    /// regular 6 h period with a fresh back-off.
    pub fn on_success(&mut self, now_s: u64) {
        self.next_at = Some(now_s.saturating_add(PERIOD_SECS));
        self.backoff_secs = BACKOFF_START_SECS;
    }

    /// A failed check-in: retry after the current back-off, then double it
    /// up to the cap.
    pub fn on_failure(&mut self, now_s: u64) {
        self.next_at = Some(now_s.saturating_add(self.backoff_secs));
        self.backoff_secs = self.backoff_secs.saturating_mul(2).min(BACKOFF_CAP_SECS);
    }

    /// The operator cancelled the attempt (Ctrl-C / Ctrl-X, Task 2 review
    /// I1).  Not a service failure, so the back-off does NOT escalate: the
    /// next attempt comes after the current retry step (1 min on a healthy
    /// schedule, the streak's pending delay inside a failure streak) and the
    /// step is not doubled.  Ruling: a cancel costs exactly one retry
    /// interval; it neither resets a streak (a dead service must not be
    /// retried faster because someone pressed Ctrl-C) nor escalates it.
    pub fn on_cancel(&mut self, now_s: u64) {
        self.next_at = Some(now_s.saturating_add(self.backoff_secs));
    }
}

/// What may be in the operator's way when a SCHEDULED check-in wants to
/// start (Task 2 review I2; fix round 2, 2026-11-26).  The check-in runs
/// inline on core 0 for up to the scheduled budget, so it starts only when
/// nobody is using the console or a window.  Snapshot taken by the caller at
/// its `Site`; `input_idle_secs` is the time since the last key, pointer or
/// console byte (`virtio_input::last_input_ticks` + `screensaver`).
// A snapshot of independent yes/no gates; a bitflag type would only hide it.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConsoleGates {
    pub command_running: bool,
    pub python_busy: bool,
    pub python_gui: bool,
    pub wm_window_focused: bool,
    pub line_in_progress: bool,
    pub input_pending: bool,
    pub sync_running: bool,
    /// A safety-link device display is live (feature `safety-link`): the
    /// safety MCU raises a display-failure alarm when the monitoring screen
    /// stops for `DISPLAY_FAIL_MS` (2 s), which a blocking check-in would
    /// cause.  Never overridable.
    pub safety_display_active: bool,
    /// The foreground shows live content right now, or the app declared
    /// itself not interruptible (fix round 3, review I-A).  Never
    /// overridable, at every site, past the cap too.
    pub live: Option<LiveContent>,
    pub input_idle_secs: u64,
}

/// What live content holds a scheduled check-in (fix round 3, 2026-11-26,
/// review I-A).  A check-in runs inline on core 0 for up to its budget, so
/// the screen does not update meanwhile; input idleness says nothing about a
/// screen people watch without touching it.  Consequence, accepted by the
/// 2026-11-26 ruling: a device whose foreground ALWAYS shows live content
/// (an always-on monitor screen, a permanent camera preview) never checks in
/// online while it does; it is visible in `cert status` and audited once per
/// streak past the cap, and the bundle is renewed by `cert load` or the next
/// time the screen is not live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveContent {
    /// Medical widgets: vitals, waveforms, the alarm bar, imaging panes.
    Medical,
    /// A demo video stream or a camera / HDMI-in / UVC preview.
    Video,
    /// Audio (or other) recording in progress.
    Recording,
    /// The USB-share / sign-in window.
    UsbShare,
    /// The app said so (`_gui.do_not_interrupt(True)`).
    DoNotInterrupt,
}

/// Where the decision is taken (fix round 2, review N-1, 2026-11-26).  The
/// main loop does not run at all while a foreground Python / NXUI app holds
/// core 0 inside CLI dispatch, so a kiosk board never reached `tick()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    /// `main.rs` loop: the console prompt owns input.
    MainLoop,
    /// A foreground Python / NXUI app's idle doze (`nexusai_gui_idle_wait`):
    /// the app is between frames, no Python code is mid-execution, and the
    /// window owns the key ring.  `stack` = `gui_stack_verdict` for the
    /// core-0 stack below this frame.
    GuiIdle { stack: GuiStack },
    /// Any other nested pump (VM hook mid-bytecode, inference callback,
    /// client wait, Rust modal loops): never starts a check-in, only
    /// records that a due one is suspended.
    Nested,
}

/// Stack verdict for `Site::GuiIdle` (fix round 3, review I-B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiStack {
    /// Headroom holds `gui_stack_need`.
    Ok,
    /// Headroom below `gui_stack_need`.
    Short,
    /// A run used more than `STACK_SAFE_SHARE` of its headroom this boot:
    /// the GUI site is off until reboot.
    Latched,
}

/// Longest a DUE scheduled check-in waits before the deferral becomes an
/// audited event (Task 3 review I-1).  Past it, a focused window needs only
/// `GUI_IDLE_AFTER_CAP_SECS` of input idleness and a stale half-typed line
/// counts as abandoned after `STALE_LINE_IDLE_SECS`; whatever still holds
/// the check-in is audited once (`sync-deferred-past-cap:<reason>`).
pub const DEFERRAL_CAP_SECS: u64 = 60 * 60;
/// Input idleness a focused window / foreground GUI app needs before a
/// scheduled check-in may freeze it for its budget (review N-2: the old cap
/// override froze a window someone was typing into and ate the keys).
pub const GUI_IDLE_SECS: u64 = 60;
/// The same, once the check-in has been deferred past the cap.
pub const GUI_IDLE_AFTER_CAP_SECS: u64 = 10;
/// A half-typed console line with no input for this long, past the cap, is
/// abandoned (review N-3: a stray byte from line noise held the check-in
/// forever).  Starting over it is lossless: the run keeps every byte typed
/// meanwhile and the console replays it onto the line afterwards.
pub const STALE_LINE_IDLE_SECS: u64 = 5 * 60;

/// Stack floor a check-in needs below the frame that starts it at
/// `Site::GuiIdle`, whatever has been measured (fix round 3, 2026-11-26,
/// review I-B).  History: round 2 set a 3200 KiB constant = 2x a 1571 KiB
/// "check-in peak" measured in QEMU.  That peak was NOT the check-in: 1552 KiB
/// of it was `sshd::set_listen_port`, whose prologue probed the 1.5 MiB
/// `TcpServer` temporary on every sshd poll from the service pump, early
/// return included (llvm-objdump; fixed out of line in `sshd.rs`).  After
/// that fix the same QEMU install run measures `MEASURED_INSTALL_PEAK_KIB`.
/// The floor keeps a wide margin over that figure for what was not measured
/// (release/LTO frame merging, a board build, a bigger bundle), and the
/// measured gate below doubles whatever any run of this boot really used.
pub const GUI_STACK_FLOOR_BYTES: usize = 1536 * 1024;

/// QEMU dev-profile peak of a scheduled check-in that installs a bundle
/// (handshake, ML-DSA-65 verify, state + bundle writes), measured after the
/// sshd fix (`make test-cert-sync`, 2026-11-26: 436 KiB at the main loop,
/// down from 1571).  Where it goes (llvm-objdump frame sizes, same build):
/// `nxcert_bundle::verify::verify_bundle` 308 KiB + 3 KiB (the 262 KiB
/// domain-separated message is a stack array there), below it the ML-DSA-65
/// verify (`VerifyingKey::decode` 84 KiB, `verify_with_context` 36 KiB);
/// the TLS client and `https_client` frames are a few KiB each.  The message
/// array stays: moving it to the heap needs an API or `alloc` change in
/// `nxcert-bundle`, which `server/certsvc` shares.  Documentation only: the
/// gate uses the live measurement, never this number.  Not board-measured.
#[allow(dead_code)] // asserted by the host test against the floor
pub const MEASURED_INSTALL_PEAK_KIB: usize = 436;

/// A run that used more than this share of the headroom it started with
/// (75 %) latches the GUI site off for the boot: the margin the gate relies
/// on was not there.
pub const STACK_SAFE_SHARE_PERCENT: usize = 75;

/// Headroom `Site::GuiIdle` needs: the floor AND twice the deepest peak any
/// scheduled run of this boot measured (`max_peak`, 0 before the first).
pub const fn gui_stack_need(max_peak: usize) -> usize {
    let doubled = max_peak.saturating_mul(2);
    if doubled > GUI_STACK_FLOOR_BYTES {
        doubled
    } else {
        GUI_STACK_FLOOR_BYTES
    }
}

pub const fn gui_stack_verdict(headroom: usize, max_peak: usize, latched: bool) -> GuiStack {
    if latched {
        GuiStack::Latched
    } else if headroom >= gui_stack_need(max_peak) {
        GuiStack::Ok
    } else {
        GuiStack::Short
    }
}

/// Whether a run that peaked at `peak` used more than the safe share of the
/// `headroom` it started with (latch the GUI site off).
pub const fn stack_peak_unsafe(peak: usize, headroom: usize) -> bool {
    // u128: no saturation, so a huge peak never compares equal.
    (peak as u128) * 100 > (headroom as u128) * (STACK_SAFE_SHARE_PERCENT as u128)
}

/// Why a due check-in did not start (status line + audit label).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferReason {
    Command,
    SyncRunning,
    Typing,
    InputPending,
    WindowActive,
    SafetyDisplay,
    ForegroundApp,
    StackHeadroom,
    /// The GUI site is latched off for this boot (review I-B).
    StackLatched,
    /// Live content on screen, or the app's do-not-interrupt switch (I-A).
    Live(LiveContent),
}

impl DeferReason {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::SyncRunning => "sync-running",
            Self::Typing => "typing",
            Self::InputPending => "input-pending",
            Self::WindowActive => "window-active",
            Self::SafetyDisplay => "safety-display",
            Self::ForegroundApp => "foreground-app",
            Self::StackHeadroom => "stack-headroom",
            Self::StackLatched => "stack-latched",
            Self::Live(LiveContent::Medical) => "live-medical",
            Self::Live(LiveContent::Video) => "live-video",
            Self::Live(LiveContent::Recording) => "recording",
            Self::Live(LiveContent::UsbShare) => "usb-share-window",
            Self::Live(LiveContent::DoNotInterrupt) => "app-do-not-interrupt",
        }
    }
}

/// Who owns typed input while a started check-in runs (`cli` background
/// input mode): the console (its bytes are kept and replayed), or a window
/// (its key ring is left alone, only the UART is read).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOwner {
    Console,
    Window,
}

/// What a tick does this round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartDecision {
    /// Nothing is due.
    NotDue,
    /// Due, but something is in the way: wait.  `audit_cap` = the cap was
    /// just crossed in this deferral streak (audit it once).
    Defer {
        reason: DeferReason,
        audit_cap: bool,
    },
    /// Due and nothing in the way.  `deferred_secs` = how long it waited.
    Start {
        owner: InputOwner,
        deferred_secs: u64,
    },
}

/// Bounded, observable deferral of a due scheduled check-in (review I-1,
/// N-1, N-3).  `since` is the monotonic second the first deferral of the
/// current due attempt was seen; `cap_audited` makes the past-cap audit once
/// per streak.  `last_reason` feeds `cert status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Deferral {
    since: Option<u64>,
    cap_audited: bool,
    last_reason: Option<DeferReason>,
    /// Monotonic second of the last `Site::GuiIdle` decision (review m-A).
    gui_seen_at: Option<u64>,
}

/// A `Site::Nested` decision within this many seconds of a `Site::GuiIdle`
/// one only reports the GUI site's reason (review m-A: the GUI loop's own
/// pump runs `note_nested` right after `gui_idle_tick`, and its
/// `foreground-app` overwrote `live-medical`, `stack-headroom`, ... in
/// `cert status` every second, and could take the past-cap audit row).
pub const GUI_SITE_PRECEDENCE_SECS: u64 = 5;

impl Deferral {
    pub const fn new() -> Self {
        Self {
            since: None,
            cap_audited: false,
            last_reason: None,
            gui_seen_at: None,
        }
    }

    /// Monotonic second the pending attempt was first deferred, if it is.
    pub const fn deferred_since(&self) -> Option<u64> {
        self.since
    }

    /// Why it is deferred right now (while `deferred_since` is `Some`).
    pub const fn reason(&self) -> Option<DeferReason> {
        self.last_reason
    }

    /// Decide one tick at `site`.
    pub fn decide(
        &mut self,
        due: bool,
        site: Site,
        gates: ConsoleGates,
        now_s: u64,
    ) -> StartDecision {
        if !due {
            *self = Self::new();
            return StartDecision::NotDue;
        }
        if site == Site::Nested {
            if let (Some(at), Some(reason)) = (self.gui_seen_at, self.last_reason) {
                if now_s.saturating_sub(at) < GUI_SITE_PRECEDENCE_SECS {
                    return StartDecision::Defer {
                        reason,
                        audit_cap: false,
                    };
                }
            }
        }
        if matches!(site, Site::GuiIdle { .. }) {
            self.gui_seen_at = Some(now_s);
        }
        let since = *self.since.get_or_insert(now_s);
        let waited = now_s.saturating_sub(since);
        let past_cap = waited >= DEFERRAL_CAP_SECS;
        match blocking_reason(site, gates, past_cap) {
            None => {
                let gui_seen_at = self.gui_seen_at;
                *self = Self::new();
                self.gui_seen_at = gui_seen_at;
                StartDecision::Start {
                    owner: input_owner(site, gates),
                    deferred_secs: waited,
                }
            }
            Some(reason) => {
                self.last_reason = Some(reason);
                let audit_cap = past_cap && !self.cap_audited;
                self.cap_audited |= audit_cap;
                StartDecision::Defer { reason, audit_cap }
            }
        }
    }
}

const fn window_owns_input(site: Site, g: ConsoleGates) -> bool {
    matches!(site, Site::GuiIdle { .. }) || g.python_gui || g.wm_window_focused
}

const fn input_owner(site: Site, g: ConsoleGates) -> InputOwner {
    if window_owns_input(site, g) {
        InputOwner::Window
    } else {
        InputOwner::Console
    }
}

/// The gate that holds a due check-in, if any.  Never overridable: a live
/// safety display, live content / do-not-interrupt, another check-in, a site that may not run one, a running
/// command / non-GUI Python at the main loop (the check-in would nest inside
/// it), unread input.  Bounded: a window in use (idleness), a half-typed
/// line (abandoned past the cap after `STALE_LINE_IDLE_SECS`).
pub const fn blocking_reason(site: Site, g: ConsoleGates, past_cap: bool) -> Option<DeferReason> {
    if g.safety_display_active {
        return Some(DeferReason::SafetyDisplay);
    }
    // Live content (fix round 3, review I-A): never interrupted, at any
    // site, past the cap too.
    if let Some(kind) = g.live {
        return Some(DeferReason::Live(kind));
    }
    if g.sync_running {
        return Some(DeferReason::SyncRunning);
    }
    match site {
        Site::Nested => return Some(DeferReason::ForegroundApp),
        Site::GuiIdle {
            stack: GuiStack::Short,
        } => return Some(DeferReason::StackHeadroom),
        Site::GuiIdle {
            stack: GuiStack::Latched,
        } => return Some(DeferReason::StackLatched),
        // At its own idle doze the foreground app IS the running command;
        // the console line belongs to nobody while it runs.
        Site::GuiIdle {
            stack: GuiStack::Ok,
        } => {}
        Site::MainLoop => {
            if g.command_running {
                return Some(DeferReason::Command);
            }
            // Python that is not a GUI app between frames (unreachable at
            // the main loop in practice: python.rs clears MP_EXEC_BUSY
            // before a background keep-alive step returns).
            if g.python_busy && !g.python_gui {
                return Some(DeferReason::ForegroundApp);
            }
        }
    }
    if g.input_pending {
        return Some(DeferReason::InputPending);
    }
    if window_owns_input(site, g) {
        let need = if past_cap {
            GUI_IDLE_AFTER_CAP_SECS
        } else {
            GUI_IDLE_SECS
        };
        if g.input_idle_secs < need {
            return Some(DeferReason::WindowActive);
        }
    }
    if g.line_in_progress
        && matches!(site, Site::MainLoop)
        && !(past_cap && g.input_idle_secs >= STALE_LINE_IDLE_SECS)
    {
        return Some(DeferReason::Typing);
    }
    None
}

/// Audit class of one check-in result.  Failure and refusal labels are
/// `&'static str` so equal results compare equal without allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncState {
    /// A newer bundle was verified and installed (always a state change).
    Installed(u64),
    UpToDate,
    NotYet,
    /// The service or the acceptance path refused (label says which).
    Refused(&'static str),
    /// Transport / configuration failure class.
    Failed(&'static str),
}

/// State-change audit rule for SCHEDULED check-ins: log the first result,
/// every installed bundle, and every change of result class or label
/// (first failure of a streak, a different failure, recovery) — never a
/// run of identical answers (6-hourly 204s, or a dead service retried with
/// back-off), which would flood the hash chain.  Operator-run `cert sync`
/// is audited every time by the caller.
pub fn should_audit(prev: Option<SyncState>, new: SyncState) -> bool {
    match (prev, new) {
        (_, SyncState::Installed(_)) | (None, _) => true,
        (Some(prev), new) => prev != new,
    }
}

// ── Trust-bundle expiry warning (owner decision 3, 2026-11-26; review
// fixes 2026-11-26) ───────────────────────────────────────────────────────
//
// Scheduled check-ins never start over live content (`blocking_reason`), so
// an always-on monitor may never check in online and its trust bundle runs
// out, which stops USB certificate mode.  That must never be a surprise.
// Review I-1 (2026-11-26): the warning used to need a HELD check-in (RAM
// state), so a board that is simply offline, has no check-in server, or just
// rebooted jumped straight to "expired".  It now depends on the bundle and
// the clock alone and NAMES the reason when one is known (`HoldReason`).  It
// starts when the remaining validity drops to
//     min(max(EXPIRY_WARN_MIN_SECS, EXPIRY_WARN_LIFETIME_PERCENT % of the
//             bundle's issued lifetime),
//         half the issued lifetime)
// certsvc issues `bundle_lifetime_days = 90` by default and rebuilds a bundle
// inside its last 7 days (server/certsvc/README.md), so 25 % (22.5 days)
// gives an operator three weeks; the 7-day floor keeps a short-lifetime
// tenant warned the server's own refresh window ahead; the half-lifetime cap
// (review M-4) keeps a bundle of under 14 days from warning its whole life.
// Under 24 h is URGENT; URGENT and EXPIRED each print one unconditional UART
// line (review I-4), deferred to a clean console (review I-5).
//
// Re-review N-1 (2026-11-27, alarm fatigue): "whatever the reason" made EVERY
// healthy board warn for ~15 days of each 90-day cycle (warning at 22.5 days,
// renewal only inside the server's last 7) — a daily note, a `cert status`
// line, the USB-window notice and a Failure audit row per boot, with no
// reason.  The rule is now two-tier:
//   (a) inside the server's refresh window less one check-in period and a
//       slack (`EXPIRY_UNCONDITIONAL_SECS`, 2026-11-27; capped at the
//       threshold for short bundles) warn whatever the reason: a healthy
//       board holds the next bundle by then;
//   (b) between that and the percentage threshold warn ONLY when a check-in
//       cannot happen (`checkin_cannot_happen`): a known hold reason, or no
//       successful check-in for `EXPIRY_STALE_PERIODS` regular periods, or
//       none at all this boot once the first due check-in had its chance.
//       "No result since boot yet" is UNKNOWN, not a hold, for at most one
//       regular period of uptime.

/// Floor of the warning window: the server's refresh window.
pub const EXPIRY_WARN_MIN_SECS: u64 = 7 * 86_400;
/// Slack for the server's own rebuild tick (certsvc default
/// `CERTSVC_SCHEDULER_INTERVAL_SECONDS` = 1 h) plus clock skew.
pub const EXPIRY_UNCONDITIONAL_SLACK_SECS: u64 = 2 * 3_600;
/// Degraded final review item 7 (2026-11-27): the "warn whatever the reason"
/// tier.  It used to equal the server's renewal window (7 days), so EVERY
/// healthy board warned (one note + one Failure audit row per bundle cycle)
/// between the 7-day mark and its next check-in after the server's rebuild.
/// The tier now starts one check-in period (`PERIOD_SECS`) plus the slack
/// later: a healthy board holds the next bundle by then.
pub const EXPIRY_UNCONDITIONAL_SECS: u64 =
    EXPIRY_WARN_MIN_SECS - PERIOD_SECS - EXPIRY_UNCONDITIONAL_SLACK_SECS;
/// Share of the issued lifetime that the warning window covers.
pub const EXPIRY_WARN_LIFETIME_PERCENT: u64 = 25;
/// Remaining validity below which the warning is urgent.
pub const EXPIRY_URGENT_SECS: u64 = 86_400;
/// One status note per this period while warning.
pub const EXPIRY_NOTE_PERIOD_SECS: u64 = 86_400;

/// Re-review N-1 (2026-11-27): regular check-in periods (`PERIOD_SECS`, 6 h)
/// without a successful check-in after which the board counts as unable to
/// check in: 4 x 6 h = 24 h — a back-off after one failure retries well inside
/// that, so only a board that is really cut off reaches it.
pub const EXPIRY_STALE_PERIODS: u64 = 4;

/// Whether a check-in cannot be expected to renew the bundle (re-review N-1,
/// 2026-11-27).  `last_success_s`: monotonic second of the last successful
/// check-in this boot (installed / up to date / no bundle yet); `any_result`:
/// a check-in finished this boot (any outcome); `now_s`: monotonic seconds
/// since boot.
/// - a known hold reason (no server, no identity, deferred, last check-in
///   failed or refused, no network): cannot;
/// - a success this boot: cannot only once it is `EXPIRY_STALE_PERIODS`
///   periods old;
/// - no success this boot: UNKNOWN (can) while no check-in has finished and
///   less than one period has passed since boot — one is due shortly after
///   boot; once a check-in finished without success, or a whole period
///   passed without any result (a board that never gets to check in, e.g.
///   one that reboots before every due attempt resolves stays unknown only
///   for its first period of each boot), it counts as cannot.
pub const fn checkin_cannot_happen(
    hold: Option<HoldReason>,
    last_success_s: Option<u64>,
    any_result: bool,
    now_s: u64,
) -> bool {
    if hold.is_some() {
        return true;
    }
    match last_success_s {
        Some(t) => now_s.saturating_sub(t) >= EXPIRY_STALE_PERIODS * PERIOD_SECS,
        None => any_result || now_s >= PERIOD_SECS,
    }
}

/// Remaining validity at which the warning starts (see the block comment).
pub const fn expiry_warn_threshold_secs(issued_at: u64, not_after: u64) -> u64 {
    let lifetime = not_after.saturating_sub(issued_at);
    let share = lifetime / 100 * EXPIRY_WARN_LIFETIME_PERCENT
        + lifetime % 100 * EXPIRY_WARN_LIFETIME_PERCENT / 100;
    let window = if share > EXPIRY_WARN_MIN_SECS {
        share
    } else {
        EXPIRY_WARN_MIN_SECS
    };
    let half = lifetime / 2;
    if window < half {
        window
    } else {
        half
    }
}

/// How close the active bundle is to `not_after`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExpiryLevel {
    /// Not near expiry.
    Fine,
    /// Inside the warning window.
    Warn,
    /// Under `EXPIRY_URGENT_SECS` left.
    Urgent,
    /// `not_after` has passed.
    Expired,
}

/// The level at wall-clock `now` (Unix seconds).  Re-review N-1
/// (2026-11-27): inside the refresh window (`EXPIRY_WARN_MIN_SECS`, or the
/// threshold when that is smaller) it warns whatever the reason (review
/// I-1); further out, up to the percentage threshold, only when
/// `cannot_check_in` ([`checkin_cannot_happen`]).
pub const fn expiry_level(
    now: u64,
    issued_at: u64,
    not_after: u64,
    cannot_check_in: bool,
) -> ExpiryLevel {
    if now >= not_after {
        return ExpiryLevel::Expired;
    }
    let left = not_after - now;
    let threshold = expiry_warn_threshold_secs(issued_at, not_after);
    let refresh = if threshold < EXPIRY_UNCONDITIONAL_SECS {
        threshold
    } else {
        EXPIRY_UNCONDITIONAL_SECS
    };
    if left < EXPIRY_URGENT_SECS {
        ExpiryLevel::Urgent
    } else if left <= refresh || (cannot_check_in && left <= threshold) {
        ExpiryLevel::Warn
    } else {
        ExpiryLevel::Fine
    }
}

/// Why the bundle is not being renewed, when known — fixed strings only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldReason {
    /// No check-in server is configured (offline `cert load` only).
    NoServer,
    /// The board identity is not provisioned.
    NoIdentity,
    /// A due check-in is deferred (live content, console use, ...).
    Deferred(DeferReason),
    /// The last check-in failed or was refused.
    LastFailed,
    /// No network address: a check-in is never even due.
    NoNetwork,
}

impl HoldReason {
    /// Text for the lines and the USB window (fixed strings).
    pub const fn text(self) -> &'static str {
        match self {
            Self::NoServer => "no check-in server configured",
            Self::NoIdentity => "board identity not provisioned",
            Self::Deferred(DeferReason::Live(_)) => "check-ins held by live content",
            Self::Deferred(_) => "check-ins held while the device is in use",
            Self::LastFailed => "last check-in failed",
            Self::NoNetwork => "no network",
        }
    }

    /// Audit label tail (fixed strings).
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoServer => "no-server",
            Self::NoIdentity => "no-identity",
            Self::Deferred(reason) => reason.label(),
            Self::LastFailed => "last-check-in-failed",
            Self::NoNetwork => "no-network",
        }
    }
}

/// The hold reason from the service's facts, most fundamental first.
pub const fn hold_reason(
    server_configured: bool,
    identity: bool,
    deferred: Option<DeferReason>,
    last_failed: bool,
    network_up: bool,
) -> Option<HoldReason> {
    if !server_configured {
        return Some(HoldReason::NoServer);
    }
    if !identity {
        return Some(HoldReason::NoIdentity);
    }
    if let Some(reason) = deferred {
        return Some(HoldReason::Deferred(reason));
    }
    if last_failed {
        return Some(HoldReason::LastFailed);
    }
    if !network_up {
        return Some(HoldReason::NoNetwork);
    }
    None
}

/// What one evaluation should emit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExpiryActions {
    /// A status note (`console_log::status_note`: UART when notices are on,
    /// the persisted console log always).
    pub note: bool,
    /// One audit row: the first time THIS bundle reaches this level.
    pub audit: bool,
}

/// Rate limiter for the expiry warnings, keyed on the bundle (review I-2):
/// one audit row per (bundle seq, level) — a Fine/Warn flap (a check-in
/// that answers "up to date", the network toggling, a clock jump) never
/// re-audits the same bundle; a NEW bundle starts afresh.  One status note
/// per `EXPIRY_NOTE_PERIOD_SECS` and on every new high level.  URGENT and
/// EXPIRED each queue one unconditional UART line per bundle (review I-4),
/// released by [`ExpiryWatch::take_loud`] only at a clean console (I-5).
/// RAM state: after a reboot the first evaluation audits once more per
/// level reached.  Not persisted on purpose — the cert state file is the
/// anti-rollback floor and keeps its format; a second file write would be
/// FS I/O from the GUI idle and nested-pump sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpiryWatch {
    level: ExpiryLevel,
    last_note_s: Option<u64>,
    bundle: Option<u64>,
    max_audited: ExpiryLevel,
    loud_pending: bool,
}

impl Default for ExpiryWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl ExpiryWatch {
    pub const fn new() -> Self {
        Self {
            level: ExpiryLevel::Fine,
            last_note_s: None,
            bundle: None,
            max_audited: ExpiryLevel::Fine,
            loud_pending: false,
        }
    }

    /// The level last stepped to.
    pub const fn level(&self) -> ExpiryLevel {
        self.level
    }

    /// A loud line is queued for the next clean console.
    pub const fn loud_pending(&self) -> bool {
        self.loud_pending
    }

    /// Step to `level` for bundle `seq` at monotonic second `now_s`.
    pub fn step(&mut self, level: ExpiryLevel, seq: u64, now_s: u64) -> ExpiryActions {
        if self.bundle != Some(seq) {
            *self = Self {
                bundle: Some(seq),
                ..Self::new()
            };
        }
        let prev = self.level;
        self.level = level;
        if level == ExpiryLevel::Fine {
            return ExpiryActions::default();
        }
        let audit = level > self.max_audited;
        if audit {
            self.max_audited = level;
            if level >= ExpiryLevel::Urgent {
                self.loud_pending = true;
            }
        }
        let note = audit
            || level > prev
            || self
                .last_note_s
                .is_none_or(|t| now_s.saturating_sub(t) >= EXPIRY_NOTE_PERIOD_SECS);
        if note {
            self.last_note_s = Some(now_s);
        }
        ExpiryActions { note, audit }
    }

    /// True once per queued loud line, and only when the console is clean
    /// (review I-5: never splice into a half-typed command, pending input
    /// or a raw transfer).  Re-review N-4 (2026-11-27): the line is consumed
    /// only while the level still has one (URGENT / EXPIRED) — a level that
    /// went back (a clock jump back, a new bundle on the way) keeps it
    /// queued instead of dropping it with nothing printed; it is written if
    /// the level comes back, and a NEW bundle drops it in `step`.
    pub fn take_loud(&mut self, console_clean: bool) -> bool {
        if console_clean && self.loud_pending && self.level >= ExpiryLevel::Urgent {
            self.loud_pending = false;
            return true;
        }
        false
    }
}

/// Whether an unconditional UART line may be written now (review I-5).
pub const fn console_clean(line_in_progress: bool, input_pending: bool, intercept: bool) -> bool {
    !line_in_progress && !input_pending && !intercept
}

/// Days (rounded down) and hours left, for the texts.
const fn days_hours(left: u64) -> (u64, u64) {
    (left / 86_400, left % 86_400 / 3_600)
}

/// The `cert status` / UART / log line, or `None` when `Fine`.
pub fn expiry_line(
    level: ExpiryLevel,
    now: u64,
    not_after: u64,
    hold: Option<HoldReason>,
) -> Option<String> {
    let left = not_after.saturating_sub(now);
    let (d, h) = days_hours(left);
    let why = hold.map_or(String::new(), |r| alloc::format!(" ({})", r.text()));
    Some(match level {
        ExpiryLevel::Fine => return None,
        ExpiryLevel::Warn => alloc::format!(
            "cert: WARNING trust bundle expires in {d} days {h} h{why}; run `cert sync` at the console, or `cert load` a new bundle"
        ),
        ExpiryLevel::Urgent => alloc::format!(
            "cert: URGENT trust bundle expires in {h} h{why}; USB certificate mode stops then; run `cert sync` at the console, or `cert load` a new bundle"
        ),
        ExpiryLevel::Expired => alloc::format!(
            "cert: trust bundle EXPIRED{why} - USB certificate mode is off; run `cert sync` at the console, or `cert load` a new bundle offline"
        ),
    })
}

/// The audit label for a level (review M-1: no `held:` part without a
/// reason).
pub fn expiry_audit_label(level: ExpiryLevel, hold: Option<HoldReason>) -> Option<String> {
    let base = match level {
        ExpiryLevel::Fine => return None,
        ExpiryLevel::Warn => "bundle-expiry-warning",
        ExpiryLevel::Urgent => "bundle-expiry-urgent",
        ExpiryLevel::Expired => "bundle-expired",
    };
    Some(match hold {
        Some(r) => alloc::format!("{base}:held:{}", r.label()),
        None => String::from(base),
    })
}

/// The one-line notice of the USB share / sign-in window (<= 64 bytes, an
/// NXUI label), or `None` when `Fine`.  Shown only in that window — never
/// drawn over a clinical display.
pub fn expiry_window_notice(level: ExpiryLevel, now: u64, not_after: u64) -> Option<String> {
    let (d, h) = days_hours(not_after.saturating_sub(now));
    Some(match level {
        ExpiryLevel::Fine => return None,
        ExpiryLevel::Warn => {
            alloc::format!("Certificates expire in {d} days: run cert sync or cert load")
        }
        ExpiryLevel::Urgent => {
            alloc::format!("Certificates expire in {h} h: run cert sync or cert load")
        }
        ExpiryLevel::Expired => String::from("Certificates EXPIRED: run cert sync or cert load"),
    })
}

/// Final review m-2 (2026-11-26): pins are a SET per host
/// (`server_pin::ServerPinRegistry`), so `server-pin add <check-in host>
/// <hash>` from SSH, an agent tool or the Python admin FFI would make an
/// attacker's leaf count as the pinned check-in server — and the board sends
/// its identity certificate (and one CertificateVerify) only to a pinned
/// server.  A pin change for the configured check-in host is therefore
/// allowed only at the local console and outside agent origin, the same
/// gate as `cert sync` / `cert load`; any other host is unaffected.  Host
/// names compare like the registry (ASCII case-insensitive), with one
/// trailing dot ignored so `host.` cannot slip past.  Review B8-1
/// (2026-11-26): the dot is stripped from the CONFIGURED host too — a build
/// baking `NEXUSAI_CERT_SYNC_HOST=host.` otherwise let a plain `host` pin
/// change through (fail open).
pub fn sync_pin_change_allowed(
    host: &str,
    sync_host: Option<&str>,
    local_console: bool,
    agent_origin: bool,
) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    let is_sync_host = sync_host.is_some_and(|sync| {
        sync.strip_suffix('.')
            .unwrap_or(sync)
            .eq_ignore_ascii_case(host)
    });
    !is_sync_host || (local_console && !agent_origin)
}
