//! `usb share|export` and `rec export|unexport|exported` console verbs
//! (2026-11-16, USB recording export plan 2 Task 4; feature `usb-mtp`).
//!
//! Thin parser over `kernel::usb_export`.  Credentials follow plan 1's
//! convention: a trailing `--by <user> <password> <code>` checked with
//! `user_store::verify_credentials` per invocation (the console has no
//! masked prompt).  `cli::should_store_history` keeps every `usb` line and
//! every `rec export|unexport` line out of history and hashes its audit row
//! as 0.  Agent-origin scripts are refused outright.
//!
//! The session passphrase is printed on ONE line containing the word
//! "secret", which `console_line::contains_sensitive` redacts from
//! `/var/log/console.log`: it is shown on the device and nowhere else.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use zeroize::Zeroize;

use crate::drivers::uart::Uart;
use crate::kernel::usb_export::{self, ExportError, PLAIN_ATTESTATION};
use crate::kernel::usb_export_rules::{
    device_verb_allowed, EndReason, ExportMode, Scope, Transport,
};
use crate::kernel::usb_share_ui::{check_form, refusal_text, StatusView};
use crate::kernel::user_cli::{caller, sign_in, split_by};
use crate::kernel::user_store::{UserError, VerifiedUser};
use crate::kernel::user_store_codec::verbs_allowed;

pub const USB_USAGE: &[&str] = &[
    "usb: usage",
    "  usb role",
    "  usb share status",
    "  usb share start --by <user> <password> <code>",
    "  usb share stop",
    "  usb share window",
    "  usb share enable|disable --by <admin> <password> <code>",
    "  usb share selftest [hold|resume|msc [readall|hold|resume]]",
    "  usb share refresh",
    "  usb share transport msc|mtp --by <admin> <password> <code>",
    "  usb export mode [encrypted|plain|cert] [--by <admin> <password> <code>]",
    "  usb export reset --by <admin> <password> <code>",
    "  usb export scope released|home --by <admin> <password> <code>",
    "  (all but role/status/stop: local console only)",
];

/// Spec §5: sign-in happens ON THE DEVICE and the passphrase is shown only
/// there — every verb except `status` / `stop` needs the local console
/// (review 2026-11-16 I-3; an SSH session holding stolen credentials must
/// not open a share for someone at the cable).
fn local_only(uart: &mut Uart, local_console: bool) -> bool {
    let agent = crate::kernel::python::script_origin_is_agent();
    if device_verb_allowed(local_console, agent) {
        return true;
    }
    uart.write_line("usb: only at the device's local console");
    false
}

const REC_USAGE: &[&str] = &[
    "rec: usage: rec export <name> --by <user> <password> <code>",
    "            rec unexport <name> --by <user> <password> <code>",
    "            rec exported",
];

fn lines(uart: &mut Uart, ls: &[&str]) {
    for l in ls {
        uart.write_line(l);
    }
}

fn tokens(args: &[u8]) -> Option<Vec<&str>> {
    core::str::from_utf8(args)
        .ok()
        .map(|t| t.split_ascii_whitespace().collect())
}

/// Sign in for a verb, printing the refusal.  `deny_note` = also write a
/// `session_denied` audit event (sign-in for a share session).
fn who(uart: &mut Uart, by: Option<(&str, &str, &str)>, deny_note: bool) -> Option<VerifiedUser> {
    match sign_in(by) {
        Ok(v) => Some(v),
        Err(e) => {
            if deny_note {
                let user = by.map_or("-", |b| b.0);
                usb_export::note_denied(user, "credentials");
            }
            uart.write_line(e.message());
            None
        }
    }
}

fn report(uart: &mut Uart, r: Result<String, ExportError>) {
    match r {
        Ok(l) => uart.write_line(&l),
        Err(e) => uart.write_line(e.message()),
    }
}

/// A PC has the MTP gadget configured (plan 3 Task 5); never on QEMU.
fn gadget_configured() -> bool {
    #[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
    {
        crate::drivers::usb_dwc3_gadget::configured()
    }
    #[cfg(not(all(feature = "usb-mtp", feature = "board-orangepi-5b")))]
    {
        false
    }
}

/// `usb role` (2026-11-16, plan 3 Task 2): open, read-only (allowed over SSH
/// like `share status`; no I2C or GPIO write) — the Type-C role, the OTG0
/// VBUS gate readback, the line VBUS and the FUSB302 identity.
fn role(uart: &mut Uart, rest: &[&str]) {
    if !rest.is_empty() {
        lines(uart, USB_USAGE);
        return;
    }
    #[cfg(feature = "board-orangepi-5b")]
    for l in crate::kernel::usb_role_svc::status_lines() {
        uart.write_line(&l);
    }
    #[cfg(not(feature = "board-orangepi-5b"))]
    uart.write_line("usb: no type-c role switch on this board");
}

// ── sign-in window (2026-11-16, plan 3 Task 6) ─────────────────────────────
//
// `usb share window` (local console only) asks `cli` to open
// `usb_share_ui::DOC`; the engine runs `usbsignin` / `usbstop` natively
// through the functions below.  The engine sees a window, not a console
// session, so the opener ARMS one claim (`open_window`) right before the
// script runs; `ui_engine::load` claims it for the document carrying the
// handlers.  A window nobody armed gets `NOT_REGISTERED` (fail closed).
// None of these is called with the `usb_export` lock held, and none calls a
// USB pump (Task 2 lock rule).

/// Set by the `usb share window` arm; `cli` opens the window (it owns the
/// Python environment and the foreground-GUI session).
static WINDOW_REQUEST: AtomicBool = AtomicBool::new(false);
/// One claim armed by `open_window` for the next `ui_engine::load`.
static WINDOW_ARMED: AtomicBool = AtomicBool::new(false);
/// A claimed window is open: closing it ends the session.
static WINDOW_LIVE: AtomicBool = AtomicBool::new(false);

pub fn take_window_request() -> bool {
    WINDOW_REQUEST.swap(false, Ordering::AcqRel)
}

/// `cli` is about to run the window script: arm one claim.
pub fn open_window() {
    WINDOW_ARMED.store(true, Ordering::Release);
}

/// `ui_engine::load` of a document with the USB handlers: true (once) when
/// the kernel opened it.
pub fn window_claim() -> bool {
    let claimed = WINDOW_ARMED.swap(false, Ordering::AcqRel);
    if claimed {
        WINDOW_LIVE.store(true, Ordering::Release);
    }
    claimed
}

/// The claimed window closed (`ui_engine::close`): the session ends
/// (`Stopped`, plan ruling: a screen board never has an invisible live
/// session).  Idempotent.
pub fn window_closed() {
    if WINDOW_LIVE.swap(false, Ordering::AcqRel) {
        let _ = usb_export::stop(EndReason::Stopped);
    }
}

/// `cli` after the window script returned, however it returned: drop an
/// unclaimed arm, and end the session if the script died before closing
/// its window.
pub fn close_window() {
    WINDOW_ARMED.store(false, Ordering::Release);
    window_closed();
}

/// `usbsignin`: `Ok(passphrase)` (None in plain mode) or the sentence for
/// `#status`.  A failed sign-in writes `session_denied` like the console's
/// `usb share start`.  The passphrase is returned to the engine for the
/// screen; nothing here prints it.
pub fn window_sign_in(user: &str, password: &str, code: &str) -> Result<Option<String>, String> {
    check_form(user, password, code).map_err(String::from)?;
    let v = match sign_in(Some((user, password, code))) {
        Ok(v) => v,
        Err(e) => {
            usb_export::note_denied(user, "credentials");
            // The name is in the session_denied row; nothing typed is echoed.
            crate::kernel::console_log::status_note("usb: sign-in window: refused");
            return Err(refusal_text(e.message()));
        }
    };
    match usb_export::start_session(&v) {
        Ok(p) => {
            crate::kernel::console_log::status_note(&format!(
                "usb: share started for {} from the sign-in window ({})",
                v.name,
                usb_export::mode().label()
            ));
            Ok(p)
        }
        Err(e) => {
            crate::kernel::console_log::status_note(&format!(
                "usb: sign-in window: {} ({})",
                e.message(),
                v.name
            ));
            Err(refusal_text(e.message()))
        }
    }
}

/// What the window shows (ruling R2's mapping).
pub fn window_view() -> StatusView {
    let st = usb_export::status();
    StatusView {
        user: st.user,
        files: u64::try_from(st.files).unwrap_or(u64::MAX),
        bytes: st.bytes,
        plain: st.mode == ExportMode::Plain,
        preparing: st.preparing,
    }
}

/// A PC was attached with sharing enabled (`usb_role_svc`, entering
/// `Device`). Certificate + MSC starts on this existing core-0 pump path;
/// every other mode only queues an atomic flag, and the idle prompt opens
/// the authenticated window. The service notes every automatic failure and
/// announces success only when a complete medium is ready; there is never a
/// sign-in-window or unencrypted fallback.
pub fn note_pc_attached() {
    // Locked by the management (2026-12-25): no new share, and no window that
    // opens for this attach once the lock is lifted.
    if crate::kernel::mdm_svc::locked() {
        return;
    }
    if usb_export::automatic_cert_msc() {
        let _ = usb_export::start_auto_cert_session();
        return;
    }
    let _ = crate::kernel::cli::queue_usb_share_window();
}

/// The role left `Device` (final-review minor 1): a sign-in window queued
/// for that attach and not yet opened by the idle prompt is dropped — the
/// PC it was for is gone.  Atomic only, like the queued attach path.
pub fn note_pc_detached() {
    crate::kernel::cli::cancel_usb_share_window();
}

/// At the idle prompt, for a queued attach: true = open the sign-in window
/// (a display is active).  Headless, the operator is told how to sign in.
/// A session already started at the console keeps running without a window:
/// the enumeration resets of this plug arrive on an unconfigured link, and
/// only a reset of a configured link ends a session (final-review
/// Important 1, `dwc3_gadget_proto::reset_ends_session`).
pub fn attach_wants_window() -> bool {
    if usb_export::automatic_cert_msc() || usb_export::status().user.is_some() {
        return false;
    }
    if crate::kernel::agent_ui::display_active() {
        return true;
    }
    crate::kernel::console_log::status_note(
        "usb: PC attached - sign in with usb share start --by <user> <password> <code>",
    );
    false
}

#[cfg(feature = "fault-injection")]
fn selftest_transfer(uart: &mut Uart, verb: &str, result: Result<u64, ExportError>) {
    match result {
        Ok(bytes) => uart.write_line(&format!("usb-selftest: {verb} ok bytes={bytes}")),
        Err(error) => uart.write_line(&format!("usb-selftest: {verb} err={}", error.code())),
    }
}

/// `usb ...`.  Returns false when the line is not one of ours (the caller
/// prints its own unknown-subcommand text).
pub fn handle_usb(args: &[u8], uart: &mut Uart, local_console: bool) -> bool {
    let Some(toks) = tokens(args) else {
        return false;
    };
    let Some((&family, rest)) = toks.split_first() else {
        return false;
    };
    if family != "share" && family != "export" && family != "role" {
        return false;
    }
    if !verbs_allowed(caller(local_console)) {
        uart.write_line(UserError::NotForAgents.message());
        return true;
    }
    if family == "role" {
        role(uart, rest);
        return true;
    }
    let Some((&verb, rest)) = rest.split_first() else {
        lines(uart, USB_USAGE);
        return true;
    };
    let (pos, by) = split_by(rest);
    let open_verb = family == "share" && (verb == "status" || verb == "stop");
    if !open_verb && !local_only(uart, local_console) {
        return true;
    }
    match (family, verb, pos) {
        ("share", "status", []) => {
            let st = usb_export::status();
            uart.write_line(&format!(
                "usb: sharing {}, mode {}",
                if st.enabled { "enabled" } else { "disabled" },
                st.mode.label()
            ));
            uart.write_line(&format!(
                "usb: scope {}, transport {}",
                st.scope.label(),
                st.transport.label()
            ));
            match (st.user, st.last_end) {
                (Some(u), _) => {
                    uart.write_line(&format!(
                        "usb: session {u} {} files={} bytes={}",
                        st.mode.label(),
                        st.files,
                        st.bytes
                    ));
                    if let Some(p) = st.preparing {
                        uart.write_line(&format!("usb: preparing {p}%"));
                    }
                }
                (None, Some(r)) => {
                    uart.write_line(&format!("usb: no session (last ended: {})", r.label()));
                }
                (None, None) => uart.write_line("usb: no session"),
            }
        }
        ("share", "start", []) => {
            let Some(v) = who(uart, by, true) else {
                return true;
            };
            match usb_export::start_session(&v) {
                Ok(Some(mut p)) => {
                    uart.write_line(&format!("usb: share started for {} (encrypted)", v.name));
                    uart.write_line(&format!("usb: share passphrase (secret, shown once): {p}"));
                    uart.write_line(
                        "usb: the PC gets each file as <name>.zip; open it with 7-Zip / WinZip / Keka and this passphrase",
                    );
                    p.zeroize();
                }
                Ok(None) => {
                    uart.write_line(&format!(
                        "usb: share started for {} ({})",
                        v.name,
                        usb_export::mode().label()
                    ));
                }
                Err(e) => uart.write_line(e.message()),
            }
        }
        // The window opens in `cli` (Python env + foreground GUI session).
        ("share", "window", []) => {
            WINDOW_REQUEST.store(true, Ordering::Release);
        }
        ("share", "stop", []) => {
            uart.write_line(if usb_export::stop(EndReason::Stopped) {
                "usb: share stopped"
            } else {
                "usb: no share session"
            });
        }
        ("share", on @ ("enable" | "disable"), []) => {
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let on = on == "enable";
            let r = usb_export::set_enabled(on, &v).map(|()| {
                String::from(if on {
                    "usb: sharing enabled"
                } else {
                    "usb: sharing disabled"
                })
            });
            report(uart, r);
        }
        // Task 4 finding c: the loopback resets the shared transport and
        // drains its event queue — never while a PC is using it.
        ("share", "selftest", _) if gadget_configured() => {
            uart.write_line("usb: selftest refused while a PC is connected");
        }
        // Fix round 2: the mass-storage loopback attaches as the next
        // session's host (`loop_hold`), so it stays out whenever the
        // gadget runs, configured or still enumerating.
        ("share", "selftest", ["msc", ..]) if usb_export::gadget_running() => {
            uart.write_line("usb: selftest msc refused while the usb gadget runs");
        }
        // USB certificate Task 5: QEMU-only attach/transfer failure arms.
        // Every hook is behind fault-injection, never a shipped image.
        #[cfg(feature = "fault-injection")]
        ("share", "selftest", ["attach"]) => {
            let automatic = usb_export::automatic_cert_msc();
            note_pc_attached();
            // A non-automatic attach queues the ordinary sign-in window. Cancel
            // that request before returning to the idle loop; the headless
            // scenario proves the requirement without opening a GUI window.
            note_pc_detached();
            uart.write_line(if automatic {
                "usb-selftest: attach automatic"
            } else {
                "usb-selftest: attach sign-in-required"
            });
        }
        #[cfg(feature = "fault-injection")]
        ("share", "selftest", ["unplug"]) => {
            let ended = usb_export::stop(EndReason::Unplugged);
            uart.write_line(&format!("usb-selftest: unplug ended={}", u8::from(ended)));
        }
        #[cfg(all(feature = "fault-injection", feature = "cert-bundle"))]
        ("share", "selftest", ["cert-drop", handle]) => match handle.parse::<u32>() {
            Ok(handle) => {
                let removed = usb_export::fault_drop_cert_object(handle);
                uart.write_line(&format!("usb-selftest: cert-drop removed={removed}"));
            }
            Err(_) => uart.write_line("usb-selftest: cert-drop <handle>"),
        },
        #[cfg(feature = "fault-injection")]
        ("share", "selftest", ["cert-open", handle]) => match handle.parse::<u32>() {
            Ok(handle) => selftest_transfer(
                uart,
                "open",
                usb_export::open_object(handle, 0, 1).map(|_| 0),
            ),
            Err(_) => uart.write_line("usb-selftest: cert-open <handle>"),
        },
        #[cfg(feature = "fault-injection")]
        ("share", "selftest", ["cert-stream", handle]) => match handle.parse::<u32>() {
            Ok(handle) => selftest_transfer(
                uart,
                "stream",
                usb_export::stream_object(handle, 0, 1, &mut |_| true),
            ),
            Err(_) => uart.write_line("usb-selftest: cert-stream <handle>"),
        },
        #[cfg(feature = "fault-injection")]
        ("share", "selftest", ["msc-eject"]) => usb_export::loopback_msc_eject(uart),
        ("share", "selftest", []) => usb_export::loopback(uart),
        ("share", "selftest", ["hold"]) => usb_export::loopback_hold(uart),
        ("share", "selftest", ["resume"]) => usb_export::loopback_resume(uart),
        ("share", "selftest", ["msc"]) => usb_export::loopback_msc(uart, false),
        ("share", "selftest", ["msc", "readall"]) => usb_export::loopback_msc(uart, true),
        ("share", "selftest", ["msc", "hold"]) => usb_export::loopback_msc_hold(uart),
        ("share", "selftest", ["msc", "resume"]) => usb_export::loopback_msc_resume(uart),
        // Fix round 1 (finding 1 pins re-presentation in QEMU).
        ("share", "refresh", []) => {
            report(
                uart,
                usb_export::refresh().map(|()| String::from("usb: drive refreshed")),
            );
        }
        ("share", "transport", [t]) => {
            let transport = match *t {
                "msc" => Transport::Msc,
                "mtp" => Transport::Mtp,
                _ => {
                    lines(uart, USB_USAGE);
                    return true;
                }
            };
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let r = usb_export::set_transport(transport, &v)
                .map(|()| format!("usb: transport {}", transport.label()));
            report(uart, r);
        }
        ("export", "scope", [sc]) => {
            let scope = match *sc {
                "released" => Scope::Released,
                "home" => Scope::Home,
                _ => {
                    lines(uart, USB_USAGE);
                    return true;
                }
            };
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let r = usb_export::set_scope(scope, &v)
                .map(|()| format!("usb: export scope {}", scope.label()));
            report(uart, r);
        }
        ("export", "mode", []) if by.is_none() => {
            uart.write_line(&format!("usb: export mode {}", usb_export::mode().label()));
        }
        ("export", "mode", [m]) => {
            let mode = match *m {
                "encrypted" => ExportMode::Encrypted,
                "plain" => ExportMode::Plain,
                "cert" => ExportMode::Cert,
                _ => {
                    lines(uart, USB_USAGE);
                    return true;
                }
            };
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let r = usb_export::set_mode(mode, &v).map(|()| match mode {
                ExportMode::Plain => {
                    format!("usb: export mode plain (attested: {PLAIN_ATTESTATION})")
                }
                ExportMode::Encrypted => String::from("usb: export mode encrypted"),
                ExportMode::Cert => String::from("usb: export mode cert (scope released)"),
            });
            report(uart, r);
        }
        ("export", "reset", []) => {
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let r = usb_export::reset(&v).map(|n| {
                format!(
                    "usb: export area reset, {n} file{} removed",
                    if n == 1 { "" } else { "s" }
                )
            });
            report(uart, r);
        }
        _ => lines(uart, USB_USAGE),
    }
    true
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

/// `rec export|unexport|exported ...`; false for every other `rec` verb.
pub fn handle_rec(args: &[u8], uart: &mut Uart, local_console: bool) -> bool {
    let Some(toks) = tokens(args) else {
        return false;
    };
    let Some((&verb, rest)) = toks.split_first() else {
        return false;
    };
    if verb != "export" && verb != "unexport" && verb != "exported" {
        return false;
    }
    if !verbs_allowed(caller(local_console)) {
        uart.write_line(UserError::NotForAgents.message());
        return true;
    }
    let (pos, by) = split_by(rest);
    if verb != "exported" && !local_only(uart, local_console) {
        return true;
    }
    match (verb, pos) {
        ("exported", []) => {
            let list = usb_export::exported();
            if list.is_empty() {
                uart.write_line("rec: no exports");
            }
            for (name, size, sha) in list {
                uart.write_line(&format!("{name}  {size}  sha256 {}", hex(&sha)));
            }
        }
        ("export", [name]) => {
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let r = usb_export::export(name, &v)
                .map(|e| format!("rec: exported {name} sha256 {}", hex(&e.sha256)));
            report(uart, r);
        }
        ("unexport", [name]) => {
            let Some(v) = who(uart, by, false) else {
                return true;
            };
            let r = usb_export::unexport(name, &v).map(|()| format!("rec: unexported {name}"));
            report(uart, r);
        }
        _ => lines(uart, REC_USAGE),
    }
    true
}
