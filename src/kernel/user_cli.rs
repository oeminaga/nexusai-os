//! `user` console verbs (2026-11-15, USB MTP recording-export spec §0;
//! plan docs/superpowers/plans/2026-11-15-device-user-management.md).
//!
//! Thin parser over `kernel::user_store`.  Credentials travel as arguments
//! (the console has no masked prompt — same convention as `wifi
//! configure`); `cli::should_store_history` keeps every `user ...` line out
//! of history and hashes its LOG-001 audit row as 0.  Privileged verbs end
//! with `--by <admin> <password> <code>` and authenticate per invocation.
//!
//! Secret hygiene: the TOTP secret and otpauth URI are printed only on lines
//! containing the word "secret", which `console_line::contains_sensitive`
//! redacts from `/var/log/console.log`; the QR is drawn on the framebuffer,
//! never as console preview rows (those are teed verbatim and a QR in the
//! log IS the secret).

use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::uart::Uart;
use crate::kernel::user_store::{self, UserError, VerifiedUser};
use crate::kernel::user_store_codec::{self as codec, Caller};

const USAGE: &[&str] = &[
    "user: usage",
    "  user list --by <admin> <password> <code>",
    "  user add <name> <role> <password> [--by <admin> <password> <code>]",
    "  user confirm <name> <password> <code>",
    "  user remove <name> --by <admin> <password> <code>",
    "  user reset-password <name> <new-password> --by <admin> <password> <code>",
    "  user reset-mfa <name> --by <admin> <password> <code>",
    "  roles: admin clinician patient auditor researcher",
];

fn usage(uart: &mut Uart) {
    for l in USAGE {
        uart.write_line(l);
    }
}

/// A 6-digit TOTP code, else None (callers report "bad credentials").
fn parse_code(tok: &str) -> Option<u32> {
    if tok.len() == 6 && tok.bytes().all(|b| b.is_ascii_digit()) {
        tok.parse().ok()
    } else {
        None
    }
}

/// Split off a trailing `--by <admin> <password> <code>`.  Returns the
/// remaining positional tokens and, if present, the credential triple.
pub(crate) fn split_by<'a>(
    toks: &'a [&'a str],
) -> (&'a [&'a str], Option<(&'a str, &'a str, &'a str)>) {
    let n = toks.len();
    if n >= 4 && toks[n - 4] == "--by" {
        (
            &toks[..n - 4],
            Some((toks[n - 3], toks[n - 2], toks[n - 1])),
        )
    } else {
        (toks, None)
    }
}

pub(crate) fn sign_in(by: Option<(&str, &str, &str)>) -> Result<VerifiedUser, UserError> {
    let (name, pw, code) = by.ok_or(UserError::NotAdmin)?;
    let code = parse_code(code).ok_or(UserError::BadCredentials)?;
    user_store::verify_credentials(name, pw.as_bytes(), code)
}

/// Print the enrolment secret (redacted from the console log) and draw the
/// QR on the screen when there is one.
fn show_enrolment(uart: &mut Uart, name: &str, uri: &str) {
    let secret = uri
        .split("secret=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .unwrap_or("");
    uart.write_line(&alloc::format!("user: totp secret {secret}"));
    uart.write_line(&alloc::format!("user: totp uri {uri}"));
    uart.write_line(&alloc::format!(
        "user: scan the QR on the screen (or type the secret) into an authenticator app, then: user confirm {name} <password> <code>"
    ));
    draw_qr(name, uri);
}

fn draw_qr(name: &str, uri: &str) {
    let (w, h) = crate::drivers::vga::mode_dims();
    if w < 320 || h < 320 {
        return;
    }
    let Ok(sym) = crate::kernel::barcode_draw::encode_named("qr", uri.as_bytes()) else {
        return;
    };
    let side = 300usize;
    let (x, y) = (w - side - 16, 16usize);
    // The QR is the TOTP secret: keep it out of screenshots and screen
    // recordings until this user confirms or is removed; the QR is wiped
    // from the screen then (2026-12-01).
    crate::kernel::screen_capture::redact_region(name, x, y, side, side);
    if crate::kernel::barcode_draw::draw_symbol(&sym, x, y, side, side).is_ok() {
        crate::drivers::vga::flush_rects(&[(x, y, side, side)]);
    }
}

fn report(uart: &mut Uart, r: Result<String, UserError>) {
    match r {
        Ok(line) => uart.write_line(&line),
        Err(e) => uart.write_line(e.message()),
    }
}

/// Who is calling.  An agent-driven line runs on the console's `CliState`
/// (`local_console` = true), so the agent-origin flag is checked first
/// (review 2026-11-16 #2).
pub(crate) fn caller(local_console: bool) -> Caller {
    if crate::kernel::python::script_origin_is_agent() {
        Caller::Agent
    } else if local_console {
        Caller::LocalConsole
    } else {
        Caller::Remote
    }
}

pub(crate) fn admin_sign_in(by: Option<(&str, &str, &str)>) -> Result<VerifiedUser, UserError> {
    let v = sign_in(by)?;
    if v.role == crate::kernel::rbac::Role::Admin {
        Ok(v)
    } else {
        Err(UserError::NotAdmin)
    }
}

/// Entry point from `cli.rs`.
pub fn handle(args: &[u8], uart: &mut Uart, local_console: bool) {
    let caller = caller(local_console);
    if !codec::verbs_allowed(caller) {
        uart.write_line(UserError::NotForAgents.message());
        return;
    }
    let Ok(text) = core::str::from_utf8(args) else {
        usage(uart);
        return;
    };
    let toks: Vec<&str> = text.split_ascii_whitespace().collect();
    let Some((&verb, rest)) = toks.split_first() else {
        usage(uart);
        return;
    };
    let (pos, by) = split_by(rest);
    match (verb, pos) {
        ("list", []) => {
            // Spec §0: list is an admin verb too — usernames + pending state
            // are the target list for lockout attempts (review #4).
            if let Err(e) = admin_sign_in(by) {
                uart.write_line(e.message());
                return;
            }
            let users = user_store::list();
            if users.is_empty() {
                uart.write_line("user: no users");
            }
            for (name, role, active, id) in users {
                let state = if active { "active" } else { "pending" };
                uart.write_line(&alloc::format!(
                    "{name:<32}  {role:<10}  {state:<7}  id={id}"
                ));
            }
        }
        ("add", [name, role, password]) => {
            let signer = match by {
                Some(_) => match sign_in(by) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        uart.write_line(e.message());
                        return;
                    }
                },
                None => None,
            };
            match user_store::add(name, role, password.as_bytes(), signer.as_ref(), caller) {
                Ok(uri) => {
                    uart.write_line(&alloc::format!(
                        "user: added {name} ({role}), confirm with: user confirm {name} <password> <code>"
                    ));
                    show_enrolment(uart, name, &uri);
                }
                Err(e) => uart.write_line(e.message()),
            }
        }
        ("confirm", [name, password, code]) if by.is_none() => {
            let r = match parse_code(code) {
                Some(c) => user_store::confirm(name, password.as_bytes(), c).map(|()| {
                    crate::kernel::screen_capture::erase_redaction(name);
                    alloc::format!("user: {name} active")
                }),
                None => Err(UserError::BadCredentials),
            };
            report(uart, r);
        }
        ("remove", [name]) => {
            let r = sign_in(by)
                .and_then(|v| user_store::remove(name, &v))
                .map(|()| {
                    crate::kernel::screen_capture::erase_redaction(name);
                    alloc::format!("user: removed {name}")
                });
            report(uart, r);
        }
        ("reset-password", [name, new_pw]) => {
            let r = sign_in(by)
                .and_then(|v| user_store::reset_password(name, new_pw.as_bytes(), &v))
                .map(|()| alloc::format!("user: password reset for {name}"));
            report(uart, r);
        }
        ("reset-mfa", [name]) => match sign_in(by).and_then(|v| user_store::reset_mfa(name, &v)) {
            Ok(uri) => {
                uart.write_line(&alloc::format!("user: authenticator reset for {name}"));
                show_enrolment(uart, name, &uri);
            }
            Err(e) => uart.write_line(e.message()),
        },
        _ => usage(uart),
    }
}
