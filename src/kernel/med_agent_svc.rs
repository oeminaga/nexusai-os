//! Agent look-ups inside a clinician's session (2026-12-23): the device's
//! side of `med_agent`.
//!
//! While a session is open the local console's input line comes here, before
//! history, the audit text, chat or planning see it (`cli.rs`).  The turn has
//! one tool, the look-up, and calls the on-device engine itself: there is no
//! path to a remote model and nothing else it could run.
//!
//! PATIENT DATA: every line of a turn goes out with `write_echo` (untee'd).
//! The model runs through `llm_engine::infer_private`, which keeps no prompt,
//! no hash and no cache entry.  Audit rows: the switch, start and end, one
//! row per typed line (hash 0) and two per look-up, with the clinician's id.
//!
//! [`ask`] (2026-12-24) is the same turn for a signed app, or for the agent
//! outside a session, that an Admin approved for one server: no session, no
//! patient of an earlier question, no other server, and the lines go to the
//! caller instead of the screen.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::llm_engine::{self, EngineErrorCode};
use super::med_agent::{
    self as rules, Asked, Found, Io, Session, Shown, State, Step, Tick, Typed, What,
};
use super::med_app_svc::Counted;
use super::med_remote::Stored;
use super::med_remote_cli::patient_line;
use super::med_remote_svc::{self as remote, Fail, Want, Who};
use super::wallclock;
use crate::drivers::uart::Uart;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;
use zeroize::Zeroize;

static STATE: Mutex<State> = Mutex::new(State::Closed);
/// The engine was busy when a session ended: its working memory is zeroed at
/// the next idle moment.
static FORGET: AtomicBool = AtomicBool::new(false);
/// An app was given an answer, and the model's caches were not cleared since.
static ANSWERED: AtomicBool = AtomicBool::new(false);

const ANSWER_MAX: usize = 1024;
pub const MAX_TOKENS: usize = 96;
const REMOTE_MODEL: &str = "a remote model is active; agent look-ups use the on-device model only (llm priority local-only)";

/// The console's inference with its spinner and Ctrl-C.
pub type Infer<'a> = dyn FnMut(&mut Uart, &str, &mut [u8]) -> Result<usize, EngineErrorCode> + 'a;

fn say(uart: &mut Uart, text: &str) {
    uart.write_line(&alloc::format!("medical remote: {text}"));
}

fn row(user: u32, result: AuditResult) {
    audit_log(user, AuditAction::MedStream, "remote/session", result, 0);
}

pub(super) fn remote_model() -> bool {
    super::llm_remote::is_configured() && super::llm_runtime::priority().allows_remote()
}

/// Asked at the start and before every look-up.
fn refusal(user: u32) -> Option<String> {
    if remote_model() {
        return Some(alloc::format!("refused - {REMOTE_MODEL}"));
    }
    if remote::stored().0 == Stored::Good {
        if !remote::is_on() {
            return Some(Fail::Off.message());
        }
        if !remote::agent_on() {
            return Some(Fail::AgentOff.message());
        }
    } else {
        return Some("the saved settings could not be read (medical remote status)".into());
    }
    let active = super::user_store::list()
        .iter()
        .any(|(_, role, active, id)| *id == user && *active && *role == "clinician");
    (!active).then(|| "refused - that clinician account is no longer active".into())
}

fn have_model() -> bool {
    #[cfg(feature = "fault-injection")]
    if !script::REPLIES.lock().is_empty() {
        return true;
    }
    llm_engine::status().loaded
}

/// `session start [minutes]`, after the clinician's sign-in at the local
/// console.
pub fn start(words: &[&str], user: u32, uart: &mut Uart) {
    let refused = |uart: &mut Uart, why: &str| {
        row(user, AuditResult::Denied);
        say(uart, why);
    };
    let Some(minutes) = rules::minutes(words) else {
        return say(uart, "session start [minutes], 5 to 60");
    };
    if let Some(why) = refusal(user) {
        return refused(uart, &why);
    }
    if remote::servers().is_empty() {
        return refused(uart, "no server is entered");
    }
    if !have_model() {
        return refused(uart, "no model is loaded (llm open selected)");
    }
    #[allow(unused_mut)]
    let mut ms = u64::from(minutes) * 60_000;
    #[cfg(feature = "fault-injection")]
    if let Some(s) = script::SECONDS.lock().take() {
        ms = s * 1000;
    }
    *STATE.lock() = State::Open(Session {
        user,
        until_ms: wallclock::monotonic_ms() + ms,
        patient: None,
    });
    row(user, AuditResult::Success);
    say(
        uart,
        &alloc::format!("agent session open for {minutes} minutes"),
    );
    uart.write_line(
        "  Type a question, for example: last potassium of the patient Miller, born 1980-01-31",
    );
    uart.write_line("  Every line is a question to the agent until you type: end");
    uart.write_line("  Nothing you type and nothing it shows is kept on this device.");
}

/// The local console's next line belongs to the session.
#[must_use]
pub fn takes_lines() -> bool {
    STATE.lock().takes_lines()
}

/// [`idle`] has something to do.
#[must_use]
pub fn wants_idle() -> bool {
    FORGET.load(Ordering::Relaxed) || ANSWERED.load(Ordering::Relaxed) || takes_lines()
}

fn forget() {
    FORGET.store(!llm_engine::forget_private(), Ordering::Relaxed);
}

fn over(user: u32) {
    row(user, AuditResult::Success);
    remote::forget_searches(Who::Agent(user));
    forget();
}

/// From the idle local console; true while the session has the console.
pub fn idle(uart: &mut Uart, typing: bool) -> bool {
    if FORGET.load(Ordering::Relaxed) {
        forget();
    }
    clear_caches();
    let (tick, user, takes) = {
        let mut s = STATE.lock();
        let user = if let State::Open(o) = &*s { o.user } else { 0 };
        let tick = s.tick(wallclock::monotonic_ms(), typing);
        (tick, user, s.takes_lines())
    };
    if tick == Tick::Over {
        over(user);
        uart.write_line("");
        say(uart, "the agent session is over (time)");
        if typing {
            say(uart, "the line you are typing will be thrown away");
        }
    }
    takes
}

/// The device was locked (`mdm_svc::locked`): an open session ends, so that it
/// is not there for whoever types first after the lock.
pub fn close() {
    let was = core::mem::replace(&mut *STATE.lock(), State::Closed);
    if let State::Open(o) = was {
        over(o.user);
    }
}

/// The session is over and part of a line was typed for it: that line goes
/// the way of one that was being typed when the time ran out.
pub fn lapse(uart: &mut Uart) {
    *STATE.lock() = State::Lapsed;
    say(uart, "the line you are typing will be thrown away");
}

/// One line typed at the local console.
pub fn line(cmd: &[u8], uart: &mut Uart, infer: &mut Infer<'_>) {
    let now = wallclock::monotonic_ms();
    let session = {
        let mut s = STATE.lock();
        // A line that comes after the end is not let out either.
        let open = match &*s {
            State::Open(o) if now < o.until_ms => Some(o.clone()),
            State::Open(o) => {
                let user = o.user;
                *s = State::Closed;
                drop(s);
                over(user);
                None
            }
            _ => {
                *s = State::Closed;
                None
            }
        };
        open
    };
    let Some(session) = session else {
        return say(
            uart,
            "the agent session is over (time); the line was thrown away",
        );
    };
    let text = String::from_utf8_lossy(cmd);
    match rules::typed(&text) {
        Typed::Nothing => {}
        Typed::End => {
            *STATE.lock() = State::Closed;
            over(session.user);
            say(uart, "agent session ended");
        }
        Typed::Status => say(
            uart,
            &alloc::format!(
                "agent session, {} minute(s) left; type a question, or: end",
                (session.until_ms - now).div_ceil(60_000)
            ),
        ),
        Typed::Question => {
            // Also a question that needs no look-up: the last patient is kept.
            if let Some(why) = refusal(session.user) {
                *STATE.lock() = State::Closed;
                over(session.user);
                say(uart, &why);
                return say(uart, "agent session ended");
            }
            // LOG-001: a row for every line a person types, without its hash.
            audit_log(
                session.user,
                AuditAction::ConsoleCommand,
                super::audit::resources::CONSOLE,
                AuditResult::Success,
                0,
            );
            let mut turn = Turn {
                user: session.user,
                uart,
                infer,
            };
            let last = session.patient.as_ref();
            let patient = rules::turn(text.trim(), last, &remote::servers(), &mut turn);
            if let State::Open(o) = &mut *STATE.lock() {
                o.patient = patient;
            }
        }
    }
}

/// One reply of the model; `infer` runs it.  The prompt and the reply buffer
/// are zeroed: freed memory is not cleared, and the records are in both.
fn reply(
    system: &str,
    user: &str,
    infer: impl FnOnce(&str, &mut [u8]) -> Result<usize, EngineErrorCode>,
) -> Result<String, EngineErrorCode> {
    let mut prompt = llm_engine::format_chat_prompt(system, user);
    let mut out = alloc::vec![0u8; ANSWER_MAX];
    let r = infer(&prompt, &mut out)
        .map(|n| String::from_utf8_lossy(out.get(..n).unwrap_or(&[])).into_owned());
    prompt.zeroize();
    out.zeroize();
    r
}

fn model_text(e: EngineErrorCode) -> String {
    match e {
        EngineErrorCode::Cancelled => String::from("cancelled"),
        e => alloc::format!("the model could not answer ({})", e.label()),
    }
}

fn fetch(step: &Step, who: Who) -> Result<Found, Fail> {
    let fhir = |want: &Want<'_>| {
        remote::fhir(&step.server, want, who).map(|mut a| {
            // The whole answer as the server sent it: only the lines go on.
            a.body.zeroize();
            Found {
                more: a.page.next.is_some(),
                lines: a.page.lines,
            }
        })
    };
    fn refs(p: &rules::Params) -> Vec<(&str, &str)> {
        p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }
    match &step.what {
        What::Read(rt, id) => fhir(&Want::Read(*rt, id)),
        What::Search(rt, p) => fhir(&Want::Search(*rt, &refs(p))),
        What::Next => fhir(&Want::Next),
        What::Patients(p) => remote::patients(&step.server, &refs(p), who).map(|f| Found {
            lines: f.patients.iter().map(patient_line).collect(),
            more: f.more,
        }),
    }
}

struct Turn<'a, 'b> {
    user: u32,
    uart: &'a mut Uart,
    infer: &'a mut Infer<'b>,
}

impl Io for Turn<'_, '_> {
    fn model(&mut self, system: &str, user: &str) -> Result<String, String> {
        #[cfg(feature = "fault-injection")]
        if let Some(r) = script::next() {
            return Ok(r);
        }
        if !llm_engine::status().loaded {
            return Err("no model is loaded; end the session, then: llm open selected".into());
        }
        reply(system, user, |prompt, out| {
            (self.infer)(self.uart, prompt, out)
        })
        .map_err(model_text)
    }

    fn look_up(&mut self, step: &Step) -> Result<Found, String> {
        if let Some(why) = refusal(self.user) {
            return Err(why);
        }
        let now = wallclock::monotonic_ms();
        if !matches!(&*STATE.lock(), State::Open(s) if now < s.until_ms) {
            return Err("the agent session is over (time)".into());
        }
        fetch(step, Who::Agent(self.user)).map_err(Fail::message)
    }

    fn show(&mut self, _: Shown, line: &str) {
        // VALUES: untee'd.
        for l in line.split('\n') {
            self.uart.write_echo(l.as_bytes());
            self.uart.write_echo(b"\r\n");
        }
    }
}

// ── One question of an app or of the agent (2026-12-24) ─────────────────────

/// As long as an inference at the console may take.
const MODEL_MS: u64 = 600_000;

/// Why there is no answer at all.  Neither holds a word of the question or of
/// a record: an app may print it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Ctrl-C.
    Cancelled,
    /// Not now, and why.
    Unavailable(String),
}

/// One question, on its own, at the server the call was approved for.  What
/// the rules have to say about the question itself (no such patient, a name
/// alone) is in the notes; `Err` is about the device or the server.
pub fn ask(
    call: &Counted,
    question: &str,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<Asked, Stopped> {
    let r = ask_inner(call, question, cancel);
    // On every way out, also without an inference: the app's next own chat
    // would start from these rows.
    remote::forget_searches(Who::App(call.caller()));
    forget();
    if r.is_ok() {
        ANSWERED.store(true, Ordering::Relaxed);
        if super::app_identity::running().is_some() {
            llm_engine::set_records_held(true);
        }
    }
    call.row(
        "app/ask",
        if r.is_ok() {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
    );
    r
}

/// One raw look-up of an app (owner decision, 2026-12-24).  What it got may go
/// into the app's own chat with the model, as an answer of [`ask`] may.
pub fn raw_read<T>(
    call: &Counted,
    run: impl FnOnce(&Counted) -> Result<T, Fail>,
) -> Result<T, Fail> {
    let r = run(call);
    if r.is_ok() {
        ANSWERED.store(true, Ordering::Relaxed);
        llm_engine::set_records_held(true);
    }
    call.row(
        "app/search",
        if matches!(r, Ok(_) | Err(Fail::NoMore)) {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
    );
    r
}

fn ask_inner(
    call: &Counted,
    question: &str,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<Asked, Stopped> {
    let not_now = |why: &str| Err(Stopped::Unavailable(why.into()));
    if takes_lines() {
        return not_now("a clinician's agent session is open; ask again when it has ended");
    }
    if remote_model() {
        return not_now(REMOTE_MODEL);
    }
    if !have_model() {
        return not_now("no model is loaded (llm open selected)");
    }
    let Some(server) = remote::servers()
        .into_iter()
        .find(|s| s.name == call.server())
    else {
        return Err(Stopped::Unavailable(Fail::NoServer.message()));
    };
    let mut io = Alone {
        call,
        cancel,
        asked: Asked::default(),
        stopped: None,
    };
    rules::turn_alone(question, &server, &mut io);
    // Half an answer is none: what was read before it is dropped, zeroed.
    match io.stopped {
        Some(why) => Err(why),
        None => Ok(io.asked),
    }
}

/// The turn of [`ask`]: lines are collected, not shown.
struct Alone<'a> {
    call: &'a Counted,
    cancel: &'a mut dyn FnMut() -> bool,
    asked: Asked,
    stopped: Option<Stopped>,
}

impl Alone<'_> {
    /// The text goes to the notes, which nobody gets then.
    fn stop(&mut self, why: Stopped) -> String {
        self.stopped = Some(why);
        String::from("stopped")
    }
}

impl Io for Alone<'_> {
    fn model(&mut self, system: &str, user: &str) -> Result<String, String> {
        #[cfg(feature = "fault-injection")]
        if let Some(r) = script::next() {
            return Ok(r);
        }
        if remote_model() {
            return Err(self.stop(Stopped::Unavailable(REMOTE_MODEL.into())));
        }
        let cancel = &mut *self.cancel;
        let started = wallclock::monotonic_ms();
        reply(system, user, |prompt, out| {
            let ticks = crate::drivers::timer::Timer::new().ticks();
            llm_engine::infer_private(prompt, MAX_TOKENS, ticks, out, |_| {
                if cancel() {
                    return Err(EngineErrorCode::Cancelled);
                }
                if wallclock::monotonic_ms().saturating_sub(started) > MODEL_MS {
                    return Err(EngineErrorCode::TimedOut);
                }
                Ok(())
            })
        })
        .map_err(|e| {
            self.stop(match e {
                EngineErrorCode::Cancelled => Stopped::Cancelled,
                e => Stopped::Unavailable(model_text(e)),
            })
        })
    }

    fn look_up(&mut self, step: &Step) -> Result<Found, String> {
        // The turn asks once more without sorting: not after a Ctrl-C.
        if self.stopped == Some(Stopped::Cancelled) || (self.cancel)() {
            return Err(self.stop(Stopped::Cancelled));
        }
        if step.server != self.call.server() {
            return Err(self.stop(Stopped::Unavailable(Fail::NoServer.message())));
        }
        self.stopped = None;
        fetch(step, Who::App(self.call.caller())).map_err(|e| {
            if e == Fail::Cancelled {
                self.stop(Stopped::Cancelled)
            } else if e.is_outage() {
                self.stop(Stopped::Unavailable(e.message()))
            } else {
                e.message()
            }
        })
    }

    fn show(&mut self, kind: Shown, line: &str) {
        self.asked.add(kind, line);
    }
}

/// An app that may ask or search has ended: its own chat with the model may
/// have held what it was told (`python.rs execute_app`).
pub fn app_ended() {
    remote::forget_app_searches();
    remote::forget_app_patients();
    forget();
    clear_caches();
    llm_engine::set_records_held(false);
}

/// A chat with records in it fills neither cache (`records_held`); this is
/// for one that does all the same.  Tried again from [`idle`] when an
/// inference was running.
fn clear_caches() {
    // The prefix store first: it is the one that can be busy, and each clear
    // of the other writes an audit row.
    if ANSWERED.load(Ordering::Relaxed) && llm_engine::llm_kvmemo_clear().is_some() {
        llm_engine::llm_prompt_cache_clear();
        ANSWERED.store(false, Ordering::Relaxed);
    }
}

/// TEST ONLY: QEMU has no model that could play the agent, and nobody waits
/// five minutes for a session to end.
#[cfg(feature = "fault-injection")]
pub mod script {
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicBool, Ordering};
    use spin::Mutex;

    pub(super) static REPLIES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    pub(super) static SECONDS: Mutex<Option<u64>> = Mutex::new(None);

    /// `fault inject med-agent-say <hex>`: the model's next reply.  In hex,
    /// so that the line itself puts no patient value into history or a log.
    pub fn say(hex: &str) {
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
            .collect();
        REPLIES
            .lock()
            .push(String::from_utf8_lossy(&bytes).into_owned());
    }

    pub fn clear() {
        REPLIES.lock().clear();
    }

    /// `fault inject med-agent-seconds <n>`: length of the next session.
    pub fn seconds(n: u64) {
        *SECONDS.lock() = Some(n);
    }

    static OPEN: AtomicBool = AtomicBool::new(false);
    static REMOTE: AtomicBool = AtomicBool::new(false);

    pub fn arm_remote() {
        REMOTE.store(true, Ordering::Release);
    }

    pub fn arm_open() {
        OPEN.store(true, Ordering::Release);
    }

    /// From the VM hook: a script is on the stack.
    pub fn tick() {
        if REMOTE.load(Ordering::Relaxed)
            && super::llm_engine::records_held()
            && REMOTE.swap(false, Ordering::AcqRel)
        {
            let _ = crate::kernel::llm_remote::configure_openai_compatible(
                "10.0.2.2",
                "sk-test-key",
                Some("m"),
            );
        }
        if OPEN.load(Ordering::Relaxed) && OPEN.swap(false, Ordering::AcqRel) {
            *super::STATE.lock() = super::State::Open(super::Session {
                user: 0,
                until_ms: super::wallclock::monotonic_ms() + 300_000,
                patient: None,
            });
        }
    }

    pub(super) fn next() -> Option<String> {
        let mut r = REPLIES.lock();
        (!r.is_empty()).then(|| r.remove(0))
    }
}
