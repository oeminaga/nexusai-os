//! The management check-in (2026-12-26): fetch the profile the hospital
//! approved for this device, leave the device's report.
//!
//! Same service, pin, device identity and gates as the trust-bundle check-in
//! (`cert_bundle_svc`), its own timetable (`nxmdm::sync`).  The service is not
//! trusted: what it sends goes where a pushed profile goes, and the signature
//! and `mdm_svc::check` decide.  Core 0 only.

use alloc::string::String;

use nxmdm::sync::{self, Answer, Timetable};
use spin::Mutex;

use crate::drivers::uart::Uart;
use crate::kernel::audit::AuditResult;
use crate::kernel::cert_bundle_svc::{
    self as service, Ask, FetchError, HttpReply, SyncGuard, SyncTarget,
};
use crate::kernel::cert_sync_policy::{ConsoleGates, Deferral, Site, StartDecision};
use crate::kernel::console_log::status_note;
use crate::kernel::{crypto, mdm_svc, private_line, wallclock};

const NOTICE: &str = "mdm: background check-in running; typed input is kept (Ctrl-C cancels)";
/// Room for the status line and headers.
const HEAD_ROOM: usize = 8 * 1024;
/// Not worth a second handshake with less than this left.
const MIN_LEFT_MS: u64 = 2_000;

struct Track {
    timetable: Timetable,
    deferral: Deferral,
    /// Result and second of the last check-in.
    last: Option<(Outcome, u64)>,
    /// The last report the service answered.
    sent: Option<Sent>,
    /// The report as last written, and its hash.
    written: Option<([u8; 32], String)>,
}

#[derive(Clone, Copy)]
struct Sent {
    hash: [u8; 32],
    at: u64,
    /// False: the service does not manage this device yet, so the same
    /// report goes with every check-in until it does.
    kept: bool,
}

static TRACK: Mutex<Track> = Mutex::new(Track {
    timetable: Timetable::new(),
    deferral: Deferral::new(),
    last: None,
    sent: None,
    written: None,
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Ok(&'static str),
    Failed(&'static str),
}

/// How a check-in takes a fetched profile.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Apply {
    /// The idle prompt looks at the folder every few seconds, says what it
    /// did and runs the commands; the report follows its change.
    AtPrompt,
    /// An app is open: a lock must not wait until it ends.
    Here,
}

/// The report was written again.
pub fn note_report(text: &str) {
    if let Some(mut track) = TRACK.try_lock() {
        track.written = Some((crypto::sha256(text.as_bytes()), String::from(text)));
    }
}

/// Why this device never checks in, if it does not.
fn hindrance() -> Option<&'static str> {
    if service::configured_target().is_none() {
        Some("this image names no service")
    } else if mdm_svc::device_id() == "unset" {
        Some("this image has no device id")
    } else if !mdm_svc::keeps_state() {
        Some("this image forgets its settings at every restart")
    } else if !service::identity_ready() {
        Some("the device has no certificate of its own")
    } else {
        None
    }
}

fn failed(error: FetchError) -> Outcome {
    Outcome::Failed(error.label())
}

/// The report to leave.  Writing it reads every installed app, which can take
/// seconds: not under an open app (`fresh` false), where the last one written
/// will do.  A profile applied just before has written it again.
fn report(fresh: bool) -> String {
    let last = if fresh {
        None
    } else {
        TRACK
            .try_lock()
            .and_then(|track| track.written.as_ref().map(|(_, text)| text.clone()))
    };
    last.unwrap_or_else(|| {
        let text = mdm_svc::report_text();
        note_report(&text);
        text
    })
}

/// One check-in: the profile, then the report.  Both share `budget_ms`, which
/// counts the time on the network only.
/// `apply` handles a profile that was not there before; false = the report is
/// not worth sending yet.
fn exchange(
    target: &SyncTarget,
    budget_ms: u64,
    scheduled: bool,
    fresh: bool,
    apply: &mut dyn FnMut() -> bool,
) -> Outcome {
    let used = core::cell::Cell::new(0u64);
    let ask = |path: &str, post: Option<&str>, cap: usize| -> Result<HttpReply, FetchError> {
        let left = budget_ms.saturating_sub(used.get());
        if left < MIN_LEFT_MS {
            return Err(FetchError::Aborted);
        }
        let ask = Ask { path, post, cap };
        // May begin while a line about a patient is worked on: the address is
        // the configured one, and the report holds nothing of a patient.
        let start = wallclock::monotonic_ms();
        let reply = private_line::own_request(|| service::exchange(target, &ask, left, scheduled));
        used.set(used.get() + wallclock::monotonic_ms().saturating_sub(start));
        reply
    };
    let reply = match ask(
        &sync::profile_path(mdm_svc::applied_seq()),
        None,
        sync::MAX_PARCEL + HEAD_ROOM,
    ) {
        Ok(reply) => reply,
        Err(error) => return failed(error),
    };
    let word = match Answer::read(reply.status, reply.body.len()) {
        Answer::Parcel => {
            let Some((profile, signature)) = sync::unpack(&reply.body) else {
                return Outcome::Failed("not-a-profile");
            };
            match mdm_svc::deliver(profile, signature) {
                Ok(true) if !apply() => return Outcome::Ok("profile fetched"),
                Ok(true) => "profile fetched",
                // Offered again: this device did not take it.
                Ok(false) => "profile not taken",
                Err(()) => return Outcome::Failed("storage"),
            }
        }
        Answer::Done => "up to date",
        Answer::NotYet => "no profile yet",
        other => return Outcome::Failed(other.label()),
    };
    let text = report(fresh);
    let hash = crypto::sha256(text.as_bytes());
    let now = wallclock::monotonic_secs();
    let sent = TRACK.try_lock().and_then(|track| track.sent);
    if sent.is_some_and(|s| s.kept && s.hash == hash && now < s.at + sync::REPORT_REPEAT_S) {
        return Outcome::Ok(word);
    }
    let reply = match ask(sync::REPORT_PATH, Some(&text), HEAD_ROOM) {
        Ok(reply) => reply,
        Err(error) => return failed(error),
    };
    let (word, kept) = match Answer::read(reply.status, reply.body.len()) {
        Answer::Done => (word, true),
        Answer::NotYet => ("device not set up at the service", false),
        other => return Outcome::Failed(other.label()),
    };
    if let Some(mut track) = TRACK.try_lock() {
        track.sent = Some(Sent {
            hash,
            at: now,
            kept,
        });
    }
    Outcome::Ok(word)
}

/// Timetable, status and, for a new kind of result, one audit row.
fn record(outcome: Outcome, asked: bool) {
    let now = wallclock::monotonic_secs();
    let mut random = [0u8; 2];
    random.copy_from_slice(&crypto::random_bytes(2));
    let changed = {
        let Some(mut track) = TRACK.try_lock() else {
            return;
        };
        match outcome {
            Outcome::Ok(_) => track.timetable.on_success(now, u16::from_le_bytes(random)),
            Outcome::Failed(why) if why == FetchError::Cancelled.label() => {
                track.timetable.on_cancel(now);
            }
            Outcome::Failed(_) => track.timetable.on_failure(now),
        }
        let before = track.last.replace((outcome, now));
        before.map(|(last, _)| last) != Some(outcome)
    };
    if changed || asked {
        let (result, word) = match outcome {
            Outcome::Ok(word) => (AuditResult::Success, word),
            Outcome::Failed(word) => (AuditResult::Failure, word),
        };
        mdm_svc::log_audit(result, &alloc::format!("sync {word}"));
    }
}

/// `mdm sync`.  `apply` shows what became of a fetched profile.
pub fn now(uart: &mut Uart, apply: &mut dyn FnMut(&mut Uart)) {
    if let Some(why) = hindrance() {
        uart.write_line(&alloc::format!("mdm: no check-in: {why}"));
        return;
    }
    let (Some(target), Some(running)) = (service::configured_target(), SyncGuard::try_enter())
    else {
        uart.write_line("mdm: a check-in is already running");
        return;
    };
    let outcome = exchange(
        &target,
        service::OPERATOR_BUDGET_MS,
        false,
        true,
        &mut || {
            apply(uart);
            true
        },
    );
    drop(running);
    record(outcome, true);
    uart.write_line(&match outcome {
        Outcome::Ok(word) => alloc::format!("mdm: check-in done: {word}"),
        Outcome::Failed(why) => alloc::format!("mdm: check-in failed ({why})"),
    });
}

/// From the hooks of `cert_bundle_svc`, about once a second or more often.
pub fn scheduled(site: Site, gates: &dyn Fn() -> ConsoleGates) {
    if service::SCHEDULED_SYNC_REFUSED_ON_THIS_BUILD || !service::has_address() {
        return;
    }
    let now = wallclock::monotonic_secs();
    let (owner, waited) = {
        let Some(mut track) = TRACK.try_lock() else {
            return;
        };
        let gates = gates();
        let app_open = site != Site::MainLoop || gates.python_gui || gates.wm_window_focused;
        let written = track.written.as_ref().map(|(hash, _)| *hash);
        let changed = written.is_some() && written != track.sent.map(|s| s.hash);
        let due = track.timetable.is_due(now, app_open, changed);
        if due && hindrance().is_some() {
            return;
        }
        match track.deferral.decide(due, site, gates, now) {
            StartDecision::NotDue
            | StartDecision::Defer {
                audit_cap: false, ..
            } => return,
            StartDecision::Defer { reason, .. } => {
                drop(track);
                mdm_svc::log_audit(
                    AuditResult::Failure,
                    &alloc::format!("sync-deferred {}", reason.label()),
                );
                return;
            }
            StartDecision::Start {
                owner,
                deferred_secs,
            } => (owner, deferred_secs),
        }
    };
    let (Some(target), Some(running)) = (service::configured_target(), SyncGuard::try_enter())
    else {
        return;
    };
    status_note(&alloc::format!(
        "mdm: background check-in running, waited {waited}s (Ctrl-C cancels)"
    ));
    let apply = if site == Site::MainLoop {
        Apply::AtPrompt
    } else {
        Apply::Here
    };
    let outcome = service::in_background(site, owner, NOTICE, || {
        let fresh = apply == Apply::AtPrompt;
        exchange(
            &target,
            service::SCHEDULED_BUDGET_MS,
            true,
            fresh,
            &mut || {
                apply == Apply::Here && {
                    apply_here();
                    true
                }
            },
        )
    });
    drop(running);
    record(outcome, false);
    match outcome {
        Outcome::Failed(why) if why == FetchError::Cancelled.label() => {
            Uart::new().write_line("mdm: background check-in cancelled");
        }
        Outcome::Ok(word) => status_note(&alloc::format!("mdm: check-in done: {word}")),
        Outcome::Failed(why) => status_note(&alloc::format!("mdm: check-in failed ({why})")),
    }
}

/// Settings and lock take effect under the open app; commands wait for the
/// idle prompt, as always.
fn apply_here() {
    match mdm_svc::check(true) {
        mdm_svc::Outcome::Applied { seq, commands } => {
            status_note(&alloc::format!(
                "mdm: profile seq {seq} applied, {commands} command(s)"
            ));
            crate::kernel::lock_screen::refresh();
        }
        mdm_svc::Outcome::Refused(r) => status_note(&alloc::format!(
            "mdm: profile refused ({} {})",
            r.code(),
            r.word()
        )),
        _ => {}
    }
}

/// For `mdm status`.
pub fn status_line() -> String {
    if let Some(why) = hindrance() {
        return alloc::format!("mdm: no check-in: {why}");
    }
    let Some(track) = TRACK.try_lock() else {
        return String::from("mdm: check-in running");
    };
    let now = wallclock::monotonic_secs();
    let last = match track.last {
        None => String::from("none since the start"),
        Some((outcome, at)) => {
            let (class, word) = match outcome {
                Outcome::Ok(word) => ("", word),
                Outcome::Failed(word) => ("failed: ", word),
            };
            alloc::format!("{class}{word}, {}s ago", now.saturating_sub(at))
        }
    };
    let next = if let (Some(_), Some(reason)) =
        (track.deferral.deferred_since(), track.deferral.reason())
    {
        alloc::format!("waits ({})", reason.label())
    } else {
        match track.timetable.next_at(false, false) {
            Some(at) => alloc::format!("in {}s", at.saturating_sub(now)),
            None => String::from("as soon as there is a network"),
        }
    };
    alloc::format!("mdm: last check-in {last}; next {next}")
}
