//! The device's own agent at patient records and at sending results
//! (2026-12-24, spec section 7a).  Rules: `med_ask`.
//!
//! Every way in runs under the approval of the name `agent`, through the
//! gates of `med_app_svc`, so nothing here is allowed that an Admin did not
//! allow.  PATIENT DATA: what is asked, sent and answered goes to the local
//! console with `write_echo` and nowhere else.

use super::app_ids::audit_user;
use super::audit::{audit_log, AuditAction, AuditResult};
use super::med_agent_svc::{self, Stopped};
use super::med_app::{Right, AGENT, AGENT_ID};
use super::med_app_svc::{self as apps, count, explain, gate};
use super::med_ask::{self as rules, Wanted};
use super::med_link::tell;
use super::python;
use crate::drivers::uart::{self, Uart};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use zeroize::Zeroizing;

/// The line the operator typed, while it is worked on.
struct Typed {
    line: Zeroizing<String>,
    /// It has been used for a send.  One typed line sends once: a plan that
    /// tries a step again must not file a result twice.
    sent: bool,
}

static TYPED: Mutex<Option<Typed>> = Mutex::new(None);

/// Until this is dropped, a plan step may use the values of `line`.
#[must_use]
pub struct TypedScope(());

/// For a line typed at the local console, never one of SSH, a script or a
/// startup app.
pub fn typed(line: &[u8]) -> TypedScope {
    *TYPED.lock() = core::str::from_utf8(line).ok().map(|l| Typed {
        line: Zeroizing::new(l.into()),
        sent: false,
    });
    TypedScope(())
}

impl Drop for TypedScope {
    fn drop(&mut self) {
        *TYPED.lock() = None;
    }
}

/// May the line's one send start?
fn first_send() -> bool {
    let mut t = TYPED.lock();
    t.as_mut()
        .is_some_and(|t| !core::mem::replace(&mut t.sent, true))
}

/// How a line ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Answered,
    Not,
    /// The next typed line is the answer to a question.
    Open,
}

/// The device's own refusal, before any gate: a fixed word, no patient data.
fn refused(what: &'static str) {
    audit_log(
        audit_user(AGENT_ID),
        AuditAction::MedStream,
        what,
        AuditResult::Denied,
        0,
    );
}

/// Not "app/ask": nobody was asked.
const NOT_ASKED: &str = "app/refused-agent-line";
const NOT_SENT: &str = "send/agent-refused";

/// Servers the agent has an approval for.  A list that does not read has
/// none; [`wants`] says so before.
fn approved(right: impl Fn(Right) -> bool) -> Vec<String> {
    let list = apps::approvals().unwrap_or_default();
    let own = list
        .all()
        .iter()
        .filter(|a| a.app == AGENT && right(a.right));
    own.map(|a| a.server.clone()).collect()
}

/// As 20261224; `None` without a clock.
fn today() -> Option<u32> {
    let now = super::wallclock::iso8601_now()?;
    let digits = now.iter().take(10).filter(|b| b.is_ascii_digit());
    Some(digits.fold(0, |n, b| n * 10 + u32::from(b - b'0')))
}

fn names_patient(line: &str) -> bool {
    rules::names_patient(line, today())
}

static STEPS: Mutex<rules::Steps> = Mutex::new(rules::Steps::new());

/// A plan step for the records of the agent loop (`med_ask::step_kept`).
#[must_use]
pub fn step_kept(cmd: &str) -> String {
    let private = super::private_line::line_active() || is_private(cmd.as_bytes());
    if !private && !rules::is_step(cmd) {
        return cmd.into();
    }
    let number = STEPS.lock().number(super::crypto::sha256(cmd.as_bytes()));
    rules::step_kept(cmd, private, number)
}

/// Is this line kept from history, logs and every model?  It names a patient,
/// and the agent has an approval, or it is not known whether it has one
/// (2026-12-24).
#[must_use]
pub fn is_private(line: &[u8]) -> bool {
    names_patient(&Zeroizing::new(String::from_utf8_lossy(line).into_owned()))
        && apps::approvals().map_or(true, |l| l.all().iter().any(|a| a.app == AGENT))
}

/// What a typed line is to the agent.
pub enum Take {
    Ask,
    #[cfg(feature = "medical-send")]
    Send(super::med_ask::SendParts),
    /// It names a patient and cannot be worked on.
    Refuse(&'static str),
}

/// Is the typed line for the agent's own look-up or send?  Only with an
/// approval; without one every line goes the way it always went.
#[must_use]
pub fn wants(line: &str) -> Option<Take> {
    let list = match apps::approvals() {
        Ok(l) => l,
        // Who may see it is not known: so not the chat either.
        Err(u) => return names_patient(line).then(|| Take::Refuse(apps::unread_text(u))),
    };
    let has = |ask: bool| {
        list.all()
            .iter()
            .any(|a| a.app == AGENT && (a.right == Right::Ask) == ask)
    };
    let (ask, send) = (has(true), has(false));
    if !ask && !send {
        return None;
    }
    match read(line) {
        Wanted::Ask if ask => Some(Take::Ask),
        Wanted::Ask => Some(Take::Refuse(
            "the agent may send, but not ask about patients (medical app allow agent ask ...); nothing was asked",
        )),
        #[cfg(feature = "medical-send")]
        Wanted::Send(parts) if send => Some(Take::Send(parts)),
        Wanted::Unclear if send => Some(Take::Refuse(
            "that is no order to send that the device understands; nothing was sent. Type it alone: Send the readings of patient <id>, <family name>, born 1980-01-31, from <device> to <server>",
        )),
        Wanted::Send(_) | Wanted::Unclear if names_patient(line) => Some(Take::Refuse(
            "the agent may ask about patients, but not send (medical app allow agent send ...); nothing was sent",
        )),
        _ => None,
    }
}

#[cfg(feature = "medical-send")]
fn with_names<R>(f: impl FnOnce(&[&str], &[&str]) -> R) -> R {
    let c = super::med_send_svc::conf();
    let servers: Vec<&str> = c.entries.iter().map(|e| e.name.as_str()).collect();
    let devices: Vec<&str> = c.labels.iter().map(|(_, l)| l.as_str()).collect();
    f(&servers, &devices)
}

fn read(line: &str) -> Wanted {
    #[cfg(feature = "medical-send")]
    return with_names(|s, d| rules::wanted(line, s, d, today()));
    #[cfg(not(feature = "medical-send"))]
    rules::wanted(line, &[], &[], today())
}

/// A line that [`wants`] took.
pub fn line(line: &str, take: Take) -> End {
    match take {
        Take::Ask => ask(line, true),
        #[cfg(feature = "medical-send")]
        Take::Send(parts) => send::order(parts, true),
        Take::Refuse(why) => {
            // By what the line wanted: an order to send is no question.
            let sends = matches!(read(line), Wanted::Send(_) | Wanted::Unclear);
            refused(if sends { NOT_SENT } else { NOT_ASKED });
            mistaken(!sends);
            tell(&alloc::format!("agent: {why}"));
            End::Not
        }
    }
}

/// `medical ask ...` (`args` = the question) and `medical send prepare ...`.
/// `person`: the operator typed the command itself at the local console.
pub fn command(sub: &str, args: &str, person: bool) -> End {
    let what = if sub == "ask" { NOT_ASKED } else { NOT_SENT };
    if uart::is_intercept_active() {
        refused(what);
        Uart::new().write_line("medical: denied: the output of this command is captured");
        return End::Not;
    }
    let step = Zeroizing::new(alloc::format!("medical {sub} {args}"));
    if !person {
        let known = python::script_origin_is_agent()
            && TYPED.lock().as_ref().is_some_and(|t| fits(&step, &t.line));
        if !known {
            refused(what);
            tell("medical: denied: this is for the local console, and a plan may only use the patient as you typed it in your line: patient=<id> in this form, with every name and birth date of the line; a step sends only when the line says nothing against it and names one patient and one device");
            return End::Not;
        }
    }
    if sub == "ask" {
        if args.is_empty() {
            tell("usage: medical ask <question, with patient=<id> or a name and the birth date>");
            return End::Not;
        }
        return ask(args, false);
    }
    #[cfg(feature = "medical-send")]
    {
        let args = args.strip_prefix("prepare").unwrap_or(args);
        let parts = with_names(|s, d| rules::prepared(args, s, d));
        send::order(parts, person)
    }
    #[cfg(not(feature = "medical-send"))]
    {
        tell("medical send: not in this build");
        End::Not
    }
}

#[cfg(feature = "medical-send")]
fn fits(step: &str, typed: &str) -> bool {
    with_names(|_, devices| rules::from_typed(step, typed, devices))
}

#[cfg(not(feature = "medical-send"))]
fn fits(step: &str, typed: &str) -> bool {
    rules::from_typed(step, typed, &[])
}

/// `taken`: by the rule for a patient's line; the operator typed no command.
fn mistaken(taken: bool) {
    if taken {
        tell(rules::PERHAPS_NONE);
    }
}

/// `taken` as in [`mistaken`].
fn ask(question: &str, taken: bool) -> End {
    let servers = approved(|r| r == Right::Ask);
    let names: Vec<&str> = servers.iter().map(String::as_str).collect();
    let server = match (rules::named_in(question, &names), names.as_slice()) {
        (Some(s), _) => s,
        (None, [one]) => String::from(*one),
        (None, []) => String::from("<name>"),
        (None, _) => {
            refused(NOT_ASKED);
            mistaken(taken);
            tell("agent: the records of which server? Name it in the question:");
            names.iter().for_each(|n| tell(&alloc::format!("  {n}")));
            return End::Not;
        }
    };
    // The agent asks, not the operator: its approval, its limits, its rows.
    let _agent = python::origin_scope(true);
    let pass = gate(Right::Ask, &server);
    // Read before it is counted: a question that is refused for its words
    // reaches no server and takes none of the hour's 60 (2026-12-24).
    if pass.is_ok() {
        let known = super::med_remote_svc::servers();
        let entry = known.iter().find(|s| s.name == server);
        if let Some(why) = entry.and_then(|s| super::med_agent::refusal_alone(question, s)) {
            refused(NOT_ASKED);
            mistaken(taken);
            tell(&Zeroizing::new(alloc::format!("agent: {why}")));
            return End::Not;
        }
    }
    let call = match pass.and_then(count) {
        Ok(c) => c,
        Err(no) => {
            tell(&alloc::format!(
                "agent: {}",
                explain(no, Right::Ask, &server)
            ));
            return End::Not;
        }
    };
    tell(&alloc::format!(
        "agent: reading the records at {server} (Ctrl-C stops)"
    ));
    let mut console = Uart::new();
    let mut cancel = || super::cli::cooperative_busy_check_cancel(&mut console);
    let a = match med_agent_svc::ask(&call, question, &mut cancel) {
        Ok(a) => a,
        Err(Stopped::Cancelled) => {
            tell("agent: cancelled");
            return End::Not;
        }
        Err(Stopped::Unavailable(why)) => {
            tell(&alloc::format!("agent: {why}"));
            return End::Not;
        }
    };
    // The refusal of a question names its word: here and in no log.
    let show = |head: &str, l: &str| {
        tell(&Zeroizing::new(alloc::format!("{head}{l}")));
    };
    mistaken(taken && a.found_nobody());
    if let Some(p) = &a.patient {
        show("  patient: ", p);
    }
    a.records.iter().for_each(|l| show("  ", l));
    a.notes.iter().for_each(|l| show("  ", l));
    let Some(text) = &a.answer else {
        return End::Not;
    };
    let by = match a.by {
        Some(super::med_agent::By::Model) => "agent: ",
        _ => "device: ",
    };
    show(by, text);
    End::Answered
}

#[cfg(feature = "medical-send")]
pub use send::{closed, open_until, reply};

#[cfg(feature = "medical-send")]
mod send {
    use super::{first_send, python, refused, rules, tell, with_names, End, NOT_SENT};
    use crate::kernel::med_app::Right;
    use crate::kernel::med_ask::Came;
    use crate::kernel::med_ask::{nothing_to_send, Part, SendParts};
    use crate::kernel::med_send_flow::{Claim, Outcome};
    use crate::kernel::med_send_svc::{app_send, conf, AppSent, Pick};
    use crate::kernel::wallclock;
    use alloc::format;
    use spin::Mutex;

    /// As every other question of `medical send`.
    const ANSWER_MS: u64 = 120_000;

    struct Open {
        parts: SendParts,
        until_ms: u64,
    }

    static OPEN: Mutex<Option<Open>> = Mutex::new(None);

    /// Nobody can answer it any more, so waiting jobs of the idle console run
    /// again (2026-12-24).  The console still holds the question: a late
    /// answer is a patient's id or name, and no command and no chat line.
    pub fn closed() -> bool {
        OPEN.lock().is_none()
    }

    /// When the open question expires.  Late, its patient is dropped.
    pub fn open_until() -> Option<u64> {
        let mut o = OPEN.lock();
        let until = o.as_ref()?.until_ms;
        if wallclock::monotonic_ms() > until {
            *o = None;
        }
        Some(until)
    }

    fn ask_for(part: Part, parts: SendParts) -> End {
        tell(&format!("agent: {}", part.question()));
        with_names(|servers, devices| {
            let list = match part {
                Part::Device => devices,
                Part::Server => servers,
                _ => return,
            };
            list.iter().for_each(|n| tell(&format!("  {n}")));
        });
        *OPEN.lock() = Some(Open {
            parts,
            until_ms: wallclock::monotonic_ms().saturating_add(ANSWER_MS),
        });
        End::Open
    }

    /// The operator's answer: one value, or anything else to leave it.
    pub fn reply(line: &[u8]) -> End {
        let Some(Open {
            mut parts,
            until_ms,
        }) = OPEN.lock().take()
        else {
            tell("agent: that question is no longer open; nothing was sent");
            return End::Not;
        };
        if wallclock::monotonic_ms() > until_ms {
            tell("agent: no answer within 2 minutes; nothing was sent");
            return End::Not;
        }
        let line = core::str::from_utf8(line).unwrap_or("").trim();
        let Some(part) = parts.missing() else {
            return End::Not;
        };
        let leave = ["", "cancel", "no", "n", "stop"];
        if leave.iter().any(|w| line.eq_ignore_ascii_case(w))
            || !with_names(|s, d| parts.set(part, line, s, d))
        {
            tell("agent: not an answer to the question; nothing was sent");
            return End::Not;
        }
        match parts.missing() {
            Some(next) => ask_for(next, parts),
            // Not all of it stood in one line: a person looks at it.
            None => go(&parts, Came::Asked),
        }
    }

    /// `person`: the operator can be asked for what is missing.
    pub fn order(parts: SendParts, person: bool) -> End {
        if let Some(w) = &parts.other {
            refused(NOT_SENT);
            tell(&format!("agent: not understood: {w}; nothing was sent"));
            tell("  The agent sends all readings of one device, for one patient:");
            tell("  Send the readings of patient <id>, <family name>, born 1980-01-31, from <device> to <server>");
            return End::Not;
        }
        match parts.missing() {
            Some(part) if person => ask_for(part, parts),
            Some(_) => {
                refused(NOT_SENT);
                tell("agent: patient, family name, birth date, device and server are needed; nothing was sent");
                End::Not
            }
            None if !first_send() => {
                refused(NOT_SENT);
                tell("agent: one typed line sends once; type it again");
                End::Not
            }
            None if person => go(&parts, Came::OneLine),
            // What a plan made of the line: a person looks at it always.
            None => go(&parts, Came::PlanStep),
        }
    }

    fn go(parts: &SendParts, came: Came) -> End {
        let (Some(id), Some(family), Some(birth), Some(label), Some(server)) = (
            &parts.id,
            &parts.family,
            &parts.birth,
            &parts.device,
            &parts.server,
        ) else {
            return End::Not;
        };
        let labels = conf().labels;
        let Some((device, _)) = labels.iter().find(|(_, l)| l == label) else {
            tell("agent: no device has that label any more; nothing was sent");
            return End::Not;
        };
        let alone = super::approved(|r| r == Right::Unattended);
        let right = if alone.contains(server) {
            Right::Unattended
        } else {
            Right::Send
        };
        let claim = Claim { id, family, birth };
        let head = alloc::vec![
            format!("The agent wants to send results to {server}."),
            "A clinician signs in to see the patient and the values.".into(),
        ];
        // The agent sends, not the operator: its approval, its limits, its rows.
        let _agent = python::origin_scope(true);
        let device = device.short();
        match app_send(right, server, &claim, &device, Pick::All, head, came) {
            AppSent::Done(s, stayed) => {
                crate::kernel::med_send_cli::tell(
                    &s,
                    false,
                    &mut crate::drivers::uart::Uart::new(),
                );
                if let Some(n) = stayed.told() {
                    tell(&format!("  Values that did not go along: {n}"));
                }
                if s.outcome == Outcome::Accepted {
                    End::Answered
                } else {
                    End::Not
                }
            }
            AppSent::NotAllowed(why) => {
                tell(&format!("agent: {why}; nothing was sent"));
                End::Not
            }
            AppSent::NotOffered(stayed, other) => {
                for l in nothing_to_send(stayed, other) {
                    tell(&l);
                }
                End::Not
            }
        }
    }
}
