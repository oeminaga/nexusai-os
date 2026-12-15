//! Pure rules of the USB sign-in window (2026-11-16, USB MTP board transport
//! plan 3 Task 6; spec docs/superpowers/specs/2026-11-15-usb-mtp-recording-
//! export-design.md §5).  Host-tested in `tests/usb_share_ui_tests.rs`; the
//! window document is validated in `tests/nxui_tests.rs`.
//!
//! * `DOC` — the NXUI window (`assets/usb/usb_share.nxui`).  Its `usbsignin`
//!   / `usbstop` buttons are native actions run by `ui_engine`, so the
//!   password and code are read and cleared in the kernel and never enter
//!   Python, the console or the log (constraints).
//! * `check_form` — refuses an empty username / password or a code that is
//!   not 6 ASCII digits BEFORE any PBKDF2 work (600k iterations: minutes
//!   under TCG), with a sentence the clinician can act on.
//! * `status_texts` — `#status` / `#counter` / `#badge` from a `StatusView`.
//!   Ruling R2: a local view struct, not `usb_export::Status` (a pure leaf
//!   cannot import the service); the engine maps one into the other.
//!
//! Every text fits an NXUI label (`ui_markup::MAX_TEXT_BYTES` = 64) except
//! the passphrase line (66), which the engine sets through
//! `App::set_text_native` (kernel-only, 128-byte cap).

use alloc::format;
use alloc::string::String;

/// The sign-in window, embedded in the kernel image.
pub const DOC: &str = include_str!("../../assets/usb/usb_share.nxui");

/// `user_store` name cap (`UserError::BadName`: max 32).
pub const MAX_USER: usize = 32;

/// Shown in `#status` when a `usbsignin` / `usbstop` fires in a window the
/// kernel did not open with `usb share window` (fail closed, like the
/// settings window's `denied` without a registered opener).
pub const NOT_REGISTERED: &str = "Open this window with: usb share window";

const NO_SESSION: &str = "Sign in to share the export folder with the PC.";
const PLAIN_BADGE: &str = "PLAIN EXPORT - files leave this device unencrypted";

/// What the window shows, mapped by the engine from `usb_export::status()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusView {
    pub user: Option<String>,
    pub files: u64,
    pub bytes: u64,
    pub plain: bool,
    /// Drive sessions (2026-11-21, USB read-only drive Task 8): `Some(pct)`
    /// while the AE-2 tags are still being computed and the PC sees BECOMING
    /// READY; the window then shows "Preparing files NN%" instead of the
    /// sent-counter.
    pub preparing: Option<u8>,
}

/// Integer percent of `done` in `total`, floored and never 100 before the
/// last byte (a rounded-up 100 would announce "ready" early).  0 for an
/// empty total.
pub fn percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let p = u128::from(done.min(total)) * 100 / u128::from(total);
    u8::try_from(p).unwrap_or(100)
}

/// The form is complete enough to try a sign-in.  First failing field wins,
/// in form order.
pub fn check_form(user: &str, password: &str, code: &str) -> Result<(), &'static str> {
    let n = user.chars().count();
    if n == 0 || n > MAX_USER {
        return Err("Enter your username.");
    }
    if password.is_empty() {
        return Err("Enter your password.");
    }
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err("The code is the 6 digits from your authenticator.");
    }
    Ok(())
}

/// The `#passphrase` line.  Shown on the screen only, never on the UART.
pub fn passphrase_text(p: &str) -> String {
    format!("Passphrase for the .zip files: {p}")
}

/// `bytes / 1 048 576` with one decimal, truncated (never more than left).
fn mb_text(bytes: u64) -> String {
    let tenths = u128::from(bytes) * 10 / 1_048_576;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// (`#status`, `#counter`, `#badge`).
pub fn status_texts(s: &StatusView) -> (String, String, String) {
    let badge = if s.plain {
        String::from(PLAIN_BADGE)
    } else {
        String::new()
    };
    match &s.user {
        None => (String::from(NO_SESSION), String::new(), badge),
        Some(_) if s.preparing.is_some() => (
            format!("Preparing files {}%", s.preparing.unwrap_or(0)),
            String::new(),
            badge,
        ),
        Some(u) => (
            format!("Sharing with the PC as {u}."),
            format!("{} files, {} MB sent", s.files, mb_text(s.bytes)),
            badge,
        ),
    }
}

/// The window's state in one word, for the status note the engine prints
/// when it changes (no user or file name: the note reaches the UART when
/// console notices are on).  Matches the branches of `status_texts`.
pub fn window_state(s: &StatusView) -> &'static str {
    match &s.user {
        None => "signed out",
        Some(_) if s.preparing.is_some() => "preparing",
        Some(_) => "sharing",
    }
}

/// A console refusal (`user: bad credentials`, `usb: sharing is disabled`)
/// as a window sentence: the subsystem prefix dropped, first letter upper.
pub fn refusal_text(msg: &str) -> String {
    let body = msg
        .strip_prefix("user: ")
        .or_else(|| msg.strip_prefix("usb: "))
        .unwrap_or(msg);
    let mut chars = body.chars();
    match chars.next() {
        Some(c) => {
            let mut out = String::with_capacity(body.len());
            out.extend(c.to_uppercase());
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}
