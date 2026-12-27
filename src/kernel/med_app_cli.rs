//! `medical app ...` (2026-12-24): an Admin says which signed app, and
//! whether the agent, may ask or send at which hospital server
//! (`med_app_svc`).
//!
//! A person at the local console only: never the agent, a script, a remote
//! session or while console output is captured, and that is decided before
//! the sign-in is read.  To let results go out without a clinician, or raw
//! records into an app, takes a typed `yes` after the warning; that line is as private as a sign-in and is
//! taken at the top of `cli.rs execute_command`.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::med_app::{patients_word, Approval, Right, AGENT, AGENT_DIGEST, PATIENTS};
use super::med_app_svc as svc;
use super::med_remote::hex;
use super::rbac::Role;
use super::{app_identity, wallclock};
use crate::drivers::uart::Uart;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

const USAGE: [&str; 8] = [
    "medical app: which signed app may use patient records, per right and server",
    "  list",
    "  allow <app> <right> server=<name> [patients=<n>]           --by <admin> <password> <code>",
    "  remove <app> [<right>] [server=<name>]                     --by <admin> <password> <code>",
    "  reset (approvals that cannot be read)                      --by <admin> <password> <code>",
    "  <right>: ask (questions in words), search (raw records), send, send-unattended",
    "  patients=<n>: search only, different patients per hour, 1 to 60 (20 when left out)",
    "  <app> = agent: the device's agent, not for search; servers: medical remote list (ask, search), medical send list (send)",
];

/// What an Admin has to know before the agent has an approval (2026-12-24): a
/// name alone cannot be told from an ordinary question.
const NAMES_A_PATIENT: [&str; 2] = [
    "A typed line with a patient's id (patient=<id>, mrn=<number>) or with a name and the birth date is kept out of history, logs and the chat model.",
    "A line with only a name (\"Where is Tanaka?\") is an ordinary chat line: it stays in the history and goes to the chat model.",
];
/// Also said when a remote model is selected later.
pub const NAME_GOES_OUT: &str =
    "A remote model is selected: a chat line with only a patient's name leaves the device.";

/// Does the agent have an approval?  An unreadable list has none that counts.
#[must_use]
pub fn agent_is_approved() -> bool {
    svc::approvals().is_ok_and(|l| l.all().iter().any(|a| a.app == AGENT))
}

/// As long as the questions of `medical send` wait.
const ANSWER_MS: u64 = 2 * 60 * 1000;

struct Pending {
    what: Approval,
    user: u32,
    until_ms: u64,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// Until when the open question can be answered.
#[must_use]
pub fn open_until() -> Option<u64> {
    PENDING.lock().as_ref().map(|p| p.until_ms)
}

fn say(uart: &mut Uart, text: &str) {
    uart.write_line(&alloc::format!("medical app: {text}"));
}

fn refused(user: u32, why: &'static str) {
    audit_log(user, AuditAction::MedStream, why, AuditResult::Denied, 0);
}

fn changed(user: u32, ok: bool, hash: u32) {
    let result = if ok {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    audit_log(
        user,
        AuditAction::ConfigChange,
        "medical/app-approvals",
        result,
        hash,
    );
}

/// `true`: a question is open and the next typed line is its answer.
/// `typed` = a person typed this very line at the local console.
pub fn handle(args: &[u8], uart: &mut Uart, typed: bool) -> bool {
    let human = typed
        && !super::python::script_origin_is_agent()
        && !crate::drivers::uart::is_intercept_active();
    if !human {
        refused(u32::MAX, "app/refused-origin");
        say(uart, "refused - a person at the local console only");
        return false;
    }
    let text = core::str::from_utf8(args).unwrap_or("");
    let toks: Vec<&str> = text.split_whitespace().collect();
    let (pos, by) = super::user_cli::split_by(&toks);
    match pos {
        [] | ["list"] => {
            list(uart);
            return false;
        }
        ["allow", _, _, _] | ["allow", _, "search", _, _] | ["remove", _, ..] | ["reset"] => {}
        _ => {
            for l in USAGE {
                uart.write_line(l);
            }
            return false;
        }
    }
    if by.is_none() {
        say(uart, "sign-in required: --by <admin> <password> <code>");
        return false;
    }
    let user = match super::user_cli::sign_in(by) {
        Ok(u) => u,
        Err(e) => {
            refused(u32::MAX, "app/refused-sign-in");
            say(uart, e.message());
            return false;
        }
    };
    if user.role != Role::Admin {
        refused(user.id, "app/refused-role");
        say(
            uart,
            &alloc::format!("refused - role {} may not", user.role.as_str()),
        );
        return false;
    }
    match pos {
        ["allow", app, right, server, more @ ..] => {
            allow(app, right, server, more.first().copied(), user.id, uart)
        }
        ["remove", app, words @ ..] => {
            remove(app, words, user.id, uart);
            false
        }
        _ => {
            let r = svc::reset();
            changed(user.id, r.is_ok(), super::crypto::crc32(b"reset"));
            say(
                uart,
                r.err()
                    .unwrap_or("no app is approved; approve them again (medical app allow)"),
            );
            false
        }
    }
}

fn hash(a: &Approval) -> u32 {
    svc::row_hash(&a.digest, a.right, &a.server)
}

/// What an approval would be for, as things are now, and the server's entry
/// as text.
fn candidate(
    app: &str,
    right: Right,
    server: &str,
    patients: u8,
) -> Result<(Approval, String), String> {
    if app == AGENT && right == Right::Search {
        return Err("the agent cannot have the right search (it can have ask)".into());
    }
    if !right.reads() && !cfg!(feature = "medical-send") {
        return Err("sending is not in this build".into());
    }
    let Some(text) = svc::entry_text(right, server) else {
        return Err(alloc::format!(
            "no such server for {} (medical {} list)",
            right.word(),
            if right.reads() { "remote" } else { "send" }
        ));
    };
    let digest = if app == AGENT {
        AGENT_DIGEST
    } else {
        let Some(r) = app_identity::installed(app)? else {
            return Err(
                "no signed app of that name (its manifest: /opt/nxapps/<app>.py.nsmf)".into(),
            );
        };
        let (cap, word) = right.capability();
        if !r.caps.contains(cap) {
            return Err(alloc::format!("the app's manifest has no right {word}"));
        }
        r.digest
    };
    let a = Approval {
        app: app.into(),
        digest,
        right,
        server: server.into(),
        entry: super::crypto::sha256(text.as_bytes()),
        patients,
    };
    Ok((a, text))
}

fn allow(
    app: &str,
    right: &str,
    server: &str,
    patients: Option<&str>,
    user: u32,
    uart: &mut Uart,
) -> bool {
    let right = Right::from_word(right);
    let patients = match patients {
        Some(w) => patients_word(w),
        None if right == Some(Right::Search) => Some(PATIENTS),
        None => Some(0),
    };
    let (Some(right), Some(server), Some(patients)) =
        (right, server.strip_prefix("server="), patients)
    else {
        for l in USAGE {
            uart.write_line(l);
        }
        return false;
    };
    let (what, text) = match candidate(app, right, server, patients) {
        Ok(c) => c,
        Err(why) => {
            changed(user, false, svc::row_hash(&AGENT_DIGEST, right, server));
            say(uart, &alloc::format!("{why}; nothing was approved"));
            return false;
        }
    };
    say(uart, &alloc::format!("{app}, {}", right.word()));
    if app == AGENT {
        uart.write_line("  the agent of this device");
    } else {
        uart.write_line(&alloc::format!("  digest {}", hex(&what.digest)));
    }
    for l in text.lines() {
        uart.write_line(&alloc::format!("  server {l}"));
    }
    if app == AGENT {
        for l in NAMES_A_PATIENT {
            say(uart, l);
        }
        if super::med_agent_svc::remote_model() {
            say(uart, NAME_GOES_OUT);
        }
    }
    match right {
        Right::Ask | Right::Send => {
            approve(what, user, uart);
            return false;
        }
        Right::Search => say(
            uart,
            &alloc::format!(
                "The app gets raw patient records from {server}, not checked answers, and nobody signs in for it. It reads one identified patient at a time, at most {patients} different patients per hour."
            ),
        ),
        Right::Unattended => {
            say(
                uart,
                &alloc::format!(
                    "Results go to {server} without anybody checking the patient or the values."
                ),
            );
            if app == AGENT {
                say(uart, "The agent sends them.");
            }
            say(
                uart,
                "The device cannot know who wears the sensor; it only checks that the patient exists.",
            );
        }
    }
    say(uart, "Type yes to approve this.");
    *PENDING.lock() = Some(Pending {
        what,
        user,
        until_ms: wallclock::monotonic_ms().saturating_add(ANSWER_MS),
    });
    true
}

/// ` patients=<n>` for raw records, nothing for the other rights.
fn patients_text(n: u8) -> String {
    if n == 0 {
        String::new()
    } else {
        alloc::format!(" patients={n}")
    }
}

fn approve(what: Approval, user: u32, uart: &mut Uart) {
    let row = hash(&what);
    let patients = what.patients;
    let text = alloc::format!(
        "approved: {} {} server={}{}",
        what.app,
        what.right.word(),
        what.server,
        patients_text(patients)
    );
    let r = svc::allow(what);
    changed(user, r.is_ok(), row);
    if r.is_ok() && patients > 0 {
        // The number itself: another limit for the same app and server has the
        // same hash in the row above.
        audit_log(
            user,
            AuditAction::ConfigChange,
            "medical/app-patients",
            AuditResult::Success,
            u32::from(patients),
        );
    }
    say(uart, r.err().unwrap_or(&text));
}

/// The line typed after the warning, as typed.
pub fn reply(line: &[u8], uart: &mut Uart) {
    let Some(p) = PENDING.lock().take() else {
        return;
    };
    let why = if wallclock::monotonic_ms() > p.until_ms {
        "No answer within 2 minutes; nothing was approved."
    } else if line != b"yes" {
        "Cancelled; nothing was approved."
    } else {
        // What the Admin read is what gets approved, or nothing.
        let now = candidate(&p.what.app, p.what.right, &p.what.server, p.what.patients);
        if now.is_ok_and(|(a, _)| a == p.what) {
            return approve(p.what, p.user, uart);
        }
        "the app or the server entry changed meanwhile; nothing was approved"
    };
    changed(p.user, false, hash(&p.what));
    say(uart, why);
}

fn remove(app: &str, words: &[&str], user: u32, uart: &mut Uart) {
    let (mut right, mut server) = (None, None);
    for w in words {
        match (Right::from_word(w), w.strip_prefix("server=")) {
            (Some(r), _) if right.is_none() => right = Some(r),
            (_, Some(s)) if server.is_none() && !s.is_empty() => server = Some(s),
            // A mistyped word must not turn into "all of them".
            _ => return say(uart, "usage: medical app help"),
        }
    }
    let r = svc::remove(app, right, server);
    changed(user, r.is_ok(), super::crypto::crc32(app.as_bytes()));
    match r {
        Ok(0) => say(
            uart,
            "nothing more to remove; the earlier removal is saved now",
        ),
        Ok(n) => say(uart, &alloc::format!("{n} approval(s) of {app} removed")),
        Err(why) => say(uart, why),
    }
}

/// Every approval, and whether it still fits the app and the server.
fn list(uart: &mut Uart) {
    let list = match svc::approvals() {
        Ok(l) => l,
        Err(u) => return say(uart, svc::unread_text(u)),
    };
    say(uart, &alloc::format!("{} approval(s)", list.all().len()));
    if svc::unsaved() {
        say(
            uart,
            "the saved file is behind: a restart brings a removed approval back (medical app remove ... again)",
        );
    }
    // The digest of an app is read from all its files: once per app.
    let mut seen: Vec<(&str, Result<[u8; 32], &'static str>)> = Vec::new();
    for a in list.all() {
        let app = a.app.as_str();
        let digest = match seen.iter().find(|(n, _)| *n == app) {
            Some((_, d)) => *d,
            None => {
                let d = if app == AGENT {
                    Ok(AGENT_DIGEST)
                } else {
                    app_identity::installed(app)
                        .and_then(|r| r.map(|r| r.digest).ok_or("not installed"))
                };
                seen.push((app, d));
                d
            }
        };
        let state = match digest {
            Err(why) => alloc::format!("NOT VALID: {why}"),
            Ok(d) => {
                match list.covers(app, &d, a.right, &a.server, &svc::entry(a.right, &a.server)) {
                    Ok(()) => "valid".into(),
                    Err(no) => alloc::format!("NOT VALID: {}", no.message(app, a.right, &a.server)),
                }
            }
        };
        let code: String = if app == AGENT {
            "-".into()
        } else {
            hex(&a.digest).chars().take(16).collect()
        };
        uart.write_line(&alloc::format!(
            "  {app} {} server={}{} digest={code} {state}",
            a.right.word(),
            a.server,
            patients_text(a.patients)
        ));
    }
}
