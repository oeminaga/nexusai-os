//! `medical send ...` (2026-12-23): sending released measurements to a
//! hospital's EHR (`med_send_svc`).
//!
//! A person at the local console only: never the agent, a script, a remote
//! session or while console output is captured, and that is decided before
//! the sign-in is read.  Patient data and values go out with `write_echo`
//! (never in the console log); the answers to the questions are taken at the
//! top of `cli.rs execute_command`, as private as a sign-in.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::console_predicates::HeldAsk;
use super::med_send::{self as rules, Dest, Mode};
use super::med_send_flow::{Outcome, Step, ANSWER_MS};
use super::med_send_gate::{self as gate, Question, SendFail, Stored, Told};
use super::med_send_svc::{self as svc, Sent};
use super::rbac::Role;
use super::wallclock;
use crate::drivers::uart::Uart;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

const USAGE: [&str; 14] = [
    "medical send: send device measurements to a hospital's EHR (values take no spaces)",
    "  status | list",
    "  results <name> patient=<id>                      --by <clinician> <password> <code>",
    "  retry <n> | discard <n>                          --by <clinician> <password> <code>",
    "  test <name>                                      --by <user> <password> <code>",
    "  on | off | remove <name> | key [renew]           --by <admin> <password> <code>",
    "  reset (settings that cannot be read)             --by <admin> <password> <code>",
    "  utc-offset <+hh:mm>                              --by <admin> ...",
    "  device <id> <label> | device remove <id>         --by <admin> ...",
    "  add hl7 <name> <host:port> ca=<sha256>|leaf=<sha256> authority=<x> [lookup=<name>]",
    "      [app=<x>] [facility=<x>] [mode=test|production]                   --by <admin> ...",
    "  add pdq <name> <host:port> ca=<sha256>|leaf=<sha256> [app=<x>] [facility=<x>] --by <admin> ...",
    "  add fhir <name> <https-url> client=<id> ca=<sha256>|leaf=<sha256> idsystem=<uri> [authority=<x>]",
    "      [scope=a,b] [token=<https-url>] [mode=test|production]             --by <admin> ...",
];

/// `discard` waits for its `yes`; a release waits in `med_send_svc`.
struct Discard {
    n: u32,
    mode: Mode,
    user: u32,
    until_ms: u64,
}

static DISCARD: Mutex<Option<Discard>> = Mutex::new(None);

/// The open question and the uptime until which it can be answered, for
/// [`idle`]; set after the question's own limit, so never before it.
static ASKED: Mutex<Option<(Question, u64)>> = Mutex::new(None);

fn asked(q: Question) {
    let until_ms = wallclock::monotonic_ms().saturating_add(ANSWER_MS);
    *ASKED.lock() = Some((q, until_ms));
}

fn say(uart: &mut Uart, text: &str) {
    uart.write_line(&alloc::format!("medical send: {text}"));
}

/// Patient data and values: on the wire, never in the console log.
fn show(uart: &mut Uart, line: &str) {
    uart.write_echo(line.as_bytes());
    uart.write_echo(b"\r\n");
}

pub(super) fn refused(user: u32, why: &'static str) {
    audit_log(user, AuditAction::MedStream, why, AuditResult::Denied, 0);
}

/// `true`: a question is open and the next typed line is its answer.
/// `typed` = a person typed this very line at the local console: neither a
/// line of a script nor of `watch`, whose next line would be the answer.
pub fn handle(args: &[u8], uart: &mut Uart, typed: bool) -> bool {
    let human = typed
        && !super::python::script_origin_is_agent()
        && !crate::drivers::uart::is_intercept_active();
    if !human {
        refused(u32::MAX, "send/refused-origin");
        say(uart, "refused - a person at the local console only");
        return false;
    }
    let text = core::str::from_utf8(args).unwrap_or("");
    let toks: Vec<&str> = text.split_whitespace().collect();
    let (pos, by) = super::user_cli::split_by(&toks);
    match pos {
        [] | ["status"] => {
            status(uart);
            return false;
        }
        ["list"] => {
            list(uart);
            return false;
        }
        _ => {}
    }
    let Some(need) = pos.first().and_then(|v| gate::need(v)) else {
        for l in USAGE {
            uart.write_line(l);
        }
        return false;
    };
    if by.is_none() {
        say(uart, "sign-in required: --by <user> <password> <code>");
        return false;
    }
    let user = match super::user_cli::sign_in(by) {
        Ok(u) => u,
        Err(e) => {
            refused(u32::MAX, "send/refused-sign-in");
            say(uart, e.message());
            return false;
        }
    };
    if !need.met(user.role == Role::Admin, user.role == Role::Clinician) {
        refused(user.id, "send/refused-role");
        say(
            uart,
            &alloc::format!("refused - role {} may not", user.role.as_str()),
        );
        return false;
    }
    match pos {
        ["results", dest, patient] => {
            let Some(id) = patient.strip_prefix("patient=").filter(|p| !p.is_empty()) else {
                say(
                    uart,
                    "usage: medical send results <name> patient=<id> --by ...",
                );
                return false;
            };
            // An older question that lost its answer must not take this one's.
            *DISCARD.lock() = None;
            match svc::start(dest, id, user.id) {
                Ok(step) => take(step, uart),
                Err(f) => {
                    say(
                        uart,
                        &alloc::format!("{}; nothing was sent", svc::message(f)),
                    );
                    false
                }
            }
        }
        ["retry", n] => {
            match number(n).and_then(|n| svc::retry(n, user.id)) {
                Ok(sent) => tell(&sent, true, uart),
                Err(f) => say(uart, &svc::message(f)),
            }
            false
        }
        ["discard", n] => ask_discard(n, user.id, uart),
        ["test", name] => {
            match svc::test(name, user.id) {
                Ok(ok) => say(uart, ok),
                Err(f) => say(uart, &svc::message(f)),
            }
            false
        }
        _ => {
            if need == gate::Need::Admin {
                change(pos, user.id, uart);
            } else {
                say(uart, "usage: medical send help");
            }
            false
        }
    }
}

fn number(n: &str) -> Result<u32, SendFail> {
    n.parse().map_err(|_| SendFail::NoPending)
}

/// Print a step; a released one is sent.  `true`: a question is open.
fn take(step: Step, uart: &mut Uart) -> bool {
    match step {
        Step::Ask(lines) => {
            for l in &lines {
                show(uart, l);
            }
            asked(Question::Results);
            true
        }
        Step::Send(release) => {
            let sent = svc::release(release);
            tell(&sent, false, uart);
            false
        }
        Step::Ended(why) => {
            say(uart, &why);
            false
        }
    }
}

/// The outcome, on the wire only.
pub(super) fn tell(s: &Sent, retry: bool, uart: &mut Uart) {
    // The reference finds a patient's result in the EHR.
    show(uart, &told(s, retry));
}

/// What became of a send, as one line for a person.
pub(super) fn told(s: &Sent, retry: bool) -> String {
    let at = gate::clock(
        wallclock::now_unix_secs().unwrap_or(0),
        svc::conf().offset_min,
    );
    gate::told(Told {
        dest: &s.dest,
        outcome: &s.outcome,
        why: &s.why,
        reference: &s.reference,
        at: &at,
        mode: s.mode,
        n: s.n,
        retry,
    })
}

fn ask_discard(n: &str, user: u32, uart: &mut Uart) -> bool {
    let open = number(n)
        .ok()
        .and_then(|n| svc::open_sends().into_iter().find(|o| o.n == n));
    let Some(o) = open else {
        say(uart, SendFail::NoPending.as_str());
        return false;
    };
    show(
        uart,
        &alloc::format!(
            "{} reading(s) to {} at {}, reference {}",
            o.readings,
            o.dest,
            gate::clock(o.at_unix, svc::conf().offset_min),
            o.reference
        ),
    );
    show(uart, "Did you check the EHR? Type yes.");
    *DISCARD.lock() = Some(Discard {
        n: o.n,
        mode: o.mode,
        user,
        until_ms: wallclock::monotonic_ms().saturating_add(ANSWER_MS),
    });
    asked(Question::Discard);
    true
}

/// The line typed after a question, as typed.  `true`: the next one is open.
pub fn reply(line: &[u8], uart: &mut Uart) -> bool {
    // Not text: no answer to any question, so it cancels.
    let line = core::str::from_utf8(line).unwrap_or("");
    *ASKED.lock() = None;
    let Some(d) = DISCARD.lock().take() else {
        return take(svc::answer(line), uart);
    };
    let late = wallclock::monotonic_ms() > d.until_ms;
    let text = if late {
        Question::Discard.expired().unwrap_or_default()
    } else if line != "yes" {
        "Cancelled; the send stays unconfirmed"
    } else if svc::discard(d.n, d.user) {
        gate::discarded(d.mode)
    } else {
        SendFail::NoPending.as_str()
    };
    say(uart, text);
    false
}

/// From the idle local console.  `typing`: a line is being typed or the
/// console does something else; `held` is the question it holds.  Printed
/// whatever `console notices` says: a result nobody has confirmed may be
/// missing in the EHR.
pub fn idle(uart: &mut Uart, typing: bool, held: Option<&HeldAsk>) {
    static IDLE: Mutex<gate::Idle> = Mutex::new(gate::Idle::new());
    let now = wallclock::monotonic_ms();
    // After `now`: what is said to have expired has.
    svc::drop_expired();
    let question = held.map(|h| match h {
        HeldAsk::SendResults => {
            let asked = *ASKED.lock();
            asked.map_or((Question::Results, None), |(q, ms)| (q, Some(ms)))
        }
        HeldAsk::AppApproval => (Question::Approval, super::med_app_cli::open_until()),
        HeldAsk::PatientPart => (Question::Results, super::med_ask_svc::open_until()),
        HeldAsk::SignIn { .. } => (Question::SignIn, None),
        _ => (Question::Other, None),
    });
    let n = svc::unconfirmed();
    let due = IDLE.lock().tick(n, now, typing, question);
    if due.expired.is_some() || due.remind {
        uart.write_line("");
    }
    if let Some(text) = due.expired {
        if matches!(question, Some((Question::SignIn | Question::Approval, _))) {
            uart.write_line(text);
        } else {
            say(uart, text);
        }
    }
    if due.remind {
        say(uart, &alloc::format!("{n} result set(s) not confirmed"));
    }
}

// ── status, list, settings ──────────────────────────────────────────────────

fn status(uart: &mut Uart) {
    let (c, open) = (svc::conf(), svc::open_sends());
    let yes = |b: bool| if b { "yes" } else { "no" };
    say(
        uart,
        &alloc::format!(
            "{}, {} entries, {} labelled device(s), utc-offset {}, keys {}, code table reviewed {}",
            if c.on { "on" } else { "off" },
            c.entries.len(),
            c.labels.len(),
            c.offset_min
                .map_or_else(|| "not set".into(), rules::show_offset),
            yes(svc::has_keys()),
            yes(svc::reviewed())
        ),
    );
    unreadable(uart);
    say(
        uart,
        &alloc::format!("{} result set(s) not confirmed", open.len()),
    );
    for o in &open {
        let at = gate::clock(o.at_unix, c.offset_min);
        uart.write_line(&gate::open_line(
            o.n, &o.dest, o.mode, o.readings, &at, o.checked,
        ));
    }
}

/// Why the saved settings or keys are not in use.
fn unreadable(uart: &mut Uart) {
    match svc::stored() {
        (Stored::Unmounted, _) | (_, Stored::Unmounted) => {
            say(uart, SendFail::Unmounted.as_str());
        }
        (settings, keys) => {
            if settings == Stored::Unreadable {
                say(uart, SendFail::SettingsUnreadable.as_str());
            }
            if keys == Stored::Unreadable {
                say(uart, SendFail::KeysUnreadable.as_str());
            }
        }
    }
    if svc::keys_unsaved() {
        say(uart, &super::med_remote_cli::unsaved_text("medical send"));
    }
}

fn list(uart: &mut Uart) {
    let c = svc::conf();
    unreadable(uart);
    say(uart, &alloc::format!("{} entries", c.entries.len()));
    for e in &c.entries {
        let what = match &e.dest {
            Dest::Hl7 {
                host,
                port,
                app,
                facility,
                authority,
                lookup,
                mode,
            } => alloc::format!(
                "hl7  {host}:{port} mode={} authority={authority} lookup={} app={app} facility={facility}",
                mode.as_str(),
                lookup.as_deref().unwrap_or("-")
            ),
            Dest::Fhir {
                base,
                client,
                scope,
                idsystem,
                authority,
                mode,
                ..
            } => alloc::format!(
                "fhir {} mode={} client={client} idsystem={idsystem} authority={} scope={}",
                super::med_remote::show_url(base),
                mode.as_str(),
                authority
                    .as_deref()
                    .unwrap_or("- (admission list not compared)"),
                scope.replace(' ', ",")
            ),
            Dest::Pdq {
                host,
                port,
                app,
                facility,
            } => alloc::format!("pdq  {host}:{port} app={app} facility={facility}"),
        };
        uart.write_line(&alloc::format!(
            "  {:<12} {what} {}",
            e.name,
            svc::trust_line(e.trust)
        ));
    }
    let all = svc::devices();
    say(uart, &alloc::format!("{} device(s)", all.len()));
    for d in &all {
        let last = match d.age_s {
            Some(s) => alloc::format!("last report {} min ago", s / 60),
            None => "no records".into(),
        };
        // The system-id is printed on, or shown by, many devices: it tells
        // the Admin which one an id stands for.
        uart.write_line(&alloc::format!(
            "  {}  {:<24} system-id {}, {last}",
            d.id.short(),
            d.label.as_deref().unwrap_or("(no label)"),
            super::med_remote::hex(&d.id.sys_id)
        ));
    }
}

fn change(pos: &[&str], user: u32, uart: &mut Uart) {
    let done = |uart: &mut Uart, what, name: &str, r: Result<(), &'static str>, text: &str| {
        let result = if r.is_ok() {
            AuditResult::Success
        } else {
            AuditResult::Failure
        };
        let hash = super::crypto::crc32(name.as_bytes());
        audit_log(user, AuditAction::ConfigChange, what, result, hash);
        say(uart, r.err().unwrap_or(text));
    };
    match pos {
        [w @ ("on" | "off")] => {
            done(uart, "medical/send-switch", w, svc::set_on(*w == "on"), w);
        }
        ["add", words @ ..] => match rules::parse_entry(words) {
            Err(e) => say(uart, e.as_str()),
            Ok(e) => {
                let name = e.name.clone();
                let r = svc::add(e);
                done(uart, "medical/send-entries", &name, r, "entry added");
            }
        },
        ["remove", name] => {
            let r = svc::remove(name);
            done(uart, "medical/send-entries", name, r, "entry removed");
        }
        ["utc-offset", o] => match rules::parse_offset(o) {
            Err(e) => say(uart, e.as_str()),
            Ok(min) => {
                let r = svc::set_offset(min);
                done(uart, "medical/send-offset", o, r, "utc-offset set");
            }
        },
        ["reset"] => {
            let r = svc::reset();
            let text = "settings are empty and sending is off; enter them again";
            done(uart, "medical/send-reset", "reset", r, text);
        }
        ["device", "remove", id] => {
            let r = svc::remove_label(id);
            done(uart, "medical/send-devices", id, r, "label removed");
        }
        ["device", id, label] => {
            let r = svc::set_label(id, label);
            done(uart, "medical/send-devices", id, r, "label set");
        }
        ["key"] => key(false, user, uart),
        ["key", "renew"] => key(true, user, uart),
        _ => say(uart, "usage: medical send help"),
    }
}

/// The public halves, for the hospital to register.
fn key(renew: bool, user: u32, uart: &mut Uart) {
    let k = match svc::public_keys(renew) {
        Ok(k) => k,
        Err(f) => return say(uart, &svc::message(f)),
    };
    if k.written {
        let hash = super::crypto::crc32(b"key");
        audit_log(
            user,
            AuditAction::ConfigChange,
            "medical/send-key",
            if k.saved {
                AuditResult::Success
            } else {
                AuditResult::Failure
            },
            hash,
        );
    }
    super::med_remote_cli::show_keys(uart, "medical send", &k);
}
