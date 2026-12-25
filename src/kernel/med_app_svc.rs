//! The hospital's approvals of apps (2026-12-24): the saved list and the one
//! gate in front of every medical function an app or the agent calls.  The
//! rules are in the pure leaf `med_app`, the console verb in `med_app_cli`.
//!
//! * A list that does not read approves nobody and is not written over: an
//!   Admin's `medical app reset` is the only way past it.
//! * [`Pass`] is made in [`gate`] and [`Counted`] in [`count`], and nowhere
//!   else, so whoever holds one was checked: neither can be copied, changed or
//!   put together.
//! * Every refusal is an audit row with the reason.  No row holds a question,
//!   a name or an id; the hash covers the app's digest, because the id of an
//!   app can be used again by another one.
//! * No lock is held while a row is written or another service is asked.

use super::app_identity::{self, Running};
use super::app_ids::audit_user;
use super::audit::{audit_log, AuditAction, AuditResult};
use super::crypto::{crc32, sha256};
use super::med_app::{self as rules, Approval, Approvals, Asked, Ledger, No, Rate, Right, Subject};
#[cfg(feature = "medical-send")]
use super::med_ask::{self, Doubt, Facts};
use super::med_link;
use super::med_remote::{self, Stored, Unread};
use super::med_remote_svc;
use super::refusals::{Kind, Refusal, Refusals, Row};
use super::sandbox::capability::{self, ScriptId, NO_SCRIPT};
use super::{fs, wallclock};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

const PATH: &str = "/etc/agentic/medical/apps.conf";

struct State {
    ledger: Ledger,
    stored: Stored,
}

static STATE: Mutex<State> = Mutex::new(State {
    ledger: Ledger::new(Approvals::new()),
    stored: Stored::Good,
});

/// RAM only, but over all runs of an app.
static RATE: Mutex<Rate> = Mutex::new(Rate::new());

#[must_use]
pub fn unread_text(u: Unread) -> &'static str {
    match u {
        Unread::Unmounted => {
            "the file system did not mount, so the approvals are not known and no app is approved; restart the device (fs check says more)"
        }
        Unread::Settings | Unread::Keys => {
            "the saved approvals could not be read, so no app is approved; restart the device, or start over without them: medical app reset --by ..."
        }
    }
}

fn ledger() -> Result<Ledger, Unread> {
    let s = STATE.lock();
    med_remote::may_change(s.stored)?;
    Ok(s.ledger.clone())
}

/// The approvals, when they could be read.
pub fn approvals() -> Result<Approvals, Unread> {
    ledger().map(|l| l.list().clone())
}

/// A removal did not reach the file: a restart brings the approval back.
#[must_use]
pub fn unsaved() -> bool {
    STATE.lock().ledger.behind()
}

pub fn boot_restore() -> Option<&'static str> {
    let file = med_link::read_stored(PATH, rules::FILE_MAX).and_then(|raw| {
        raw.map(|b| {
            let text = core::str::from_utf8(&b).map_err(|_| ())?;
            Approvals::parse(text).map_err(|_| ())
        })
        .transpose()
    });
    let (stored, list) = med_link::at_boot(PATH, file);
    let mut s = STATE.lock();
    s.stored = stored;
    s.ledger = Ledger::new(list.unwrap_or_default());
    match stored {
        Stored::Good => None,
        Stored::Unmounted => Some("medical app: the file system did not mount; no app is approved"),
        Stored::Unreadable => Some("medical app: saved approvals unreadable; no app is approved"),
    }
}

/// TEST ONLY (`fault inject med-app-save-fail|ok`): the list does not write.
#[cfg(feature = "fault-injection")]
pub static FAIL_SAVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn save(list: &Approvals) -> bool {
    #[cfg(feature = "fault-injection")]
    if FAIL_SAVE.load(core::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    med_link::make_dirs();
    fs::upsert_file_path(PATH, list.text().as_bytes()).is_ok()
}

/// An approval counts only once it is saved: one that a restart forgets would
/// look like a revoked one.
pub fn allow(a: Approval) -> Result<(), &'static str> {
    let mut next = ledger()
        .map_err(unread_text)?
        .with(a)
        .map_err(|_| "32 approvals are the most there can be (medical app remove)")?;
    if !save(next.list()) {
        return Err("could not save; nothing was approved");
    }
    next.saved(true);
    STATE.lock().ledger = next;
    Ok(())
}

/// Takes effect at the next call, also of a running app and also when the
/// file cannot be written; then the next try writes it, also when it finds
/// nothing more to remove (`Ok(0)`).
pub fn remove(
    app: &str,
    right: Option<Right>,
    server: Option<&str>,
) -> Result<usize, &'static str> {
    let mut l = ledger().map_err(unread_text)?;
    let n = l
        .remove(app, right, server)
        .ok_or("no such approval (medical app list)")?;
    STATE.lock().ledger = l.clone();
    let ok = save(l.list());
    STATE.lock().ledger.saved(ok);
    if !ok {
        return Err("removed, but could not save: a restart brings the approval back; try again");
    }
    Ok(n)
}

/// `medical app reset`: the only way past a list that does not read.
pub fn reset() -> Result<(), &'static str> {
    match STATE.lock().stored {
        Stored::Good => return Err("the saved approvals can be read; nothing was reset"),
        Stored::Unmounted => return Err(unread_text(Unread::Unmounted)),
        Stored::Unreadable => {}
    }
    match fs::delete_path(PATH) {
        Ok(()) | Err(fs::FsError::NotFound) => {}
        Err(_) => return Err("the file could not be removed; nothing changed"),
    }
    let mut s = STATE.lock();
    s.ledger = Ledger::default();
    s.stored = Stored::Good;
    Ok(())
}

/// The whole entry an approval for `right` at `server` is bound to, as text;
/// `None` = this function has no such server, or it cannot be read.
#[must_use]
pub fn entry_text(right: Right, server: &str) -> Option<String> {
    match right {
        Right::Ask => med_remote_svc::servers()
            .iter()
            .find(|s| s.name == server)
            .map(med_remote::render_server),
        #[cfg(feature = "medical-send")]
        Right::Send | Right::Unattended => {
            super::med_send_gate::approved_text(&super::med_send_svc::conf(), server)
        }
        #[cfg(not(feature = "medical-send"))]
        Right::Send | Right::Unattended => None,
    }
}

#[must_use]
pub fn entry(right: Right, server: &str) -> [u8; 32] {
    entry_text(right, server).map_or(rules::NO_ENTRY, |t| sha256(t.as_bytes()))
}

fn is_on(right: Right) -> bool {
    match right {
        Right::Ask => med_remote_svc::is_on(),
        #[cfg(feature = "medical-send")]
        Right::Send | Right::Unattended => super::med_send_svc::conf().on,
        #[cfg(not(feature = "medical-send"))]
        Right::Send | Right::Unattended => false,
    }
}

/// One call that may go on, once it is counted.  Private fields: only
/// [`gate`] makes one, and nobody turns it into one for another server or
/// right.
#[derive(Debug)]
pub struct Pass {
    user: u32,
    right: Right,
    server: String,
    script: ScriptId,
    /// [`row_hash`] for the audit rows of this call.
    hash: u32,
}

/// A [`Pass`] that was counted against the hour's limit: what the functions
/// behind the gate take.  Only [`count`] makes one, and it uses the pass up,
/// so one pass is one call.
#[derive(Debug)]
pub struct Counted(Pass);

/// Proof that an Admin approved exactly this app for sending without a
/// clinician to exactly this server: what `med_send_flow::Flow::unattended`
/// asks for.  Only a [`Counted`] gives one, and only for that right.
#[cfg(feature = "medical-send")]
#[derive(Debug)]
pub struct Unattended {
    user: u32,
    hash: u32,
    server: String,
}

#[cfg(feature = "medical-send")]
impl Unattended {
    #[must_use]
    pub fn user(&self) -> u32 {
        self.user
    }

    #[must_use]
    pub fn hash(&self) -> u32 {
        self.hash
    }

    #[must_use]
    pub fn server(&self) -> &str {
        &self.server
    }
}

/// Whether a counted call may send without a person (2026-12-24).
#[cfg(feature = "medical-send")]
pub enum Alone {
    /// Not approved for that.
    No,
    /// An app: the approval is enough.
    App(Unattended),
    /// The agent: the device has to say first why no person is needed.
    Agent(Unjustified),
}

/// The agent's approval to send without a person, before its reasons were
/// checked.  Only [`Unjustified::justify`] makes the proof out of it, so
/// there is no way around that step.
#[cfg(feature = "medical-send")]
pub struct Unjustified(Unattended);

#[cfg(feature = "medical-send")]
impl Unjustified {
    /// The proof and the lines that say why; a doubt uses the approval up.
    pub fn justify(self, f: &Facts) -> Result<(Unattended, Vec<String>), Doubt> {
        med_ask::justify(f).map(|why| (self.0, why))
    }
}

/// Whom a request to a hospital's server is made for.  Only a [`Counted`]
/// gives one, so nobody reaches a server as an app without the gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller(u32);

impl Caller {
    #[must_use]
    pub fn user(self) -> u32 {
        self.0
    }
}

/// What a [`Counted`] was given for.  A person may take two minutes, and the
/// approval can be gone by then.
#[derive(Debug)]
pub struct Standing {
    user: u32,
    right: Right,
    server: String,
    hash: u32,
}

impl Standing {
    /// Would the gate still say yes to the same app?  Not one more call.
    pub fn holds(&self) -> Result<(), No> {
        match look(self.right, &self.server) {
            Ok(p) if p.user == self.user && p.hash == self.hash => Ok(()),
            Ok(p) => {
                refused(p.user, No::Changed, p.hash);
                Err(No::Changed)
            }
            Err(r) => Err(r.told()),
        }
    }
}

impl Counted {
    /// To ask again, directly before something leaves the device.
    #[must_use]
    pub fn standing(&self) -> Standing {
        Standing {
            user: self.0.user,
            right: self.0.right,
            server: self.0.server.clone(),
            hash: self.0.hash,
        }
    }

    #[must_use]
    pub fn caller(&self) -> Caller {
        Caller(self.0.user)
    }

    #[must_use]
    pub fn right(&self) -> Right {
        self.0.right
    }

    #[must_use]
    pub fn server(&self) -> &str {
        &self.0.server
    }

    /// [`row_hash`] of this call.
    #[must_use]
    pub fn hash(&self) -> u32 {
        self.0.hash
    }

    /// The agent itself, not an app it started.
    #[must_use]
    pub fn is_agent(&self) -> bool {
        self.0.script == rules::AGENT_ID
    }

    /// [`Alone::No`]: a clinician has to release what this call sends.
    #[cfg(feature = "medical-send")]
    #[must_use]
    pub fn alone(&self) -> Alone {
        if self.0.right != Right::Unattended {
            return Alone::No;
        }
        let proof = Unattended {
            user: self.0.user,
            hash: self.0.hash,
            server: self.0.server.clone(),
        };
        if self.is_agent() {
            Alone::Agent(Unjustified(proof))
        } else {
            Alone::App(proof)
        }
    }

    /// The row of what became of this call.
    pub fn row(&self, what: &'static str, result: AuditResult) {
        audit_log(
            self.0.user,
            AuditAction::MedStream,
            what,
            result,
            self.0.hash,
        );
    }
}

impl Pass {
    /// Whom the audit rows name (`app_ids::audit_user`).
    #[must_use]
    pub fn user(&self) -> u32 {
        self.user
    }

    #[must_use]
    pub fn right(&self) -> Right {
        self.right
    }

    #[must_use]
    pub fn server(&self) -> &str {
        &self.server
    }

    /// [`row_hash`] of this call.
    #[must_use]
    pub fn hash(&self) -> u32 {
        self.hash
    }
}

/// For an audit row: which code, which right, which server.  Text that is no
/// server name is left out: it may be the question.
#[must_use]
pub fn row_hash(digest: &[u8; 32], right: Right, server: &str) -> u32 {
    let mut b = digest.to_vec();
    b.extend_from_slice(right.word().as_bytes());
    b.push(0);
    b.extend_from_slice(rules::server_name(server, "").as_bytes());
    crc32(&b)
}

/// The app whose code runs right now, not one that merely holds the identity.
fn running_app() -> Option<Running> {
    app_identity::running().filter(|r| r.script == capability::current_script())
}

/// The agent itself: no app and no other script is running.  An unsigned
/// script the agent started is a script, not the agent.
fn agent_alone() -> bool {
    super::python::script_origin_is_agent()
        && capability::current_script() == NO_SCRIPT
        && app_identity::running().is_none()
}

/// May whoever is calling use `right` at `server`, now?
pub fn gate(right: Right, server: &str) -> Result<Pass, No> {
    look(right, server).map_err(Refused::told)
}

/// [`gate`] for seeing what could be sent: either way of sending will do.
/// The refusal is about the right the app has, when it has only one.
pub fn gate_any_send(server: &str) -> Result<Pass, (No, Right)> {
    let first = match look(Right::Send, server) {
        Ok(p) => return Ok(p),
        Err(r) => r,
    };
    let second = match look(Right::Unattended, server) {
        Ok(p) => return Ok(p),
        Err(r) => r,
    };
    let lacks = |r: &Refused| matches!(r.no, No::NoRight | No::NotApproved);
    let other = match first.no {
        No::NoRight => second.no != No::NoRight,
        No::NotApproved => !lacks(&second),
        _ => false,
    };
    Err(if other {
        (second.told(), Right::Unattended)
    } else {
        (first.told(), Right::Send)
    })
}

/// A refusal nobody was told yet.
struct Refused {
    user: u32,
    no: No,
    hash: u32,
}

impl Refused {
    fn told(self) -> No {
        refused(self.user, self.no, self.hash);
        self.no
    }
}

fn look(right: Right, server: &str) -> Result<Pass, Refused> {
    let app = running_app();
    let (subject, script, digest) = match &app {
        Some(r) => (Subject::App(r), Some(r.script), r.digest),
        None if agent_alone() => (Subject::Agent, Some(rules::AGENT_ID), rules::AGENT_DIGEST),
        None => (Subject::None, None, rules::AGENT_DIGEST),
    };
    let asked = Asked {
        captured: crate::drivers::uart::is_intercept_active(),
        agent_origin: super::python::script_origin_is_agent(),
        subject,
        right,
        server,
        entry: entry(right, server),
        on: is_on(right),
    };
    let list = approvals();
    match (rules::check(&asked, list.as_ref().map_err(|e| *e)), script) {
        (Ok(()), Some(script)) => Ok(Pass {
            user: audit_user(script),
            right,
            server: String::from(server),
            script,
            hash: row_hash(&digest, right, server),
        }),
        (r, script) => {
            let no = r.err().unwrap_or(No::NoIdentity);
            // Nobody in particular: neither the system nor a device user.
            let user = script.map_or(u32::MAX, audit_user);
            Err(Refused {
                user,
                no,
                hash: row_hash(&digest, right, server),
            })
        }
    }
}

/// May the caller know how many sends of the device have no known outcome?
/// That names no server, so there is no approval to look for: the right in
/// the manifest will do.  The agent has no manifest: it needs an approval to
/// send to some server.
#[cfg(feature = "medical-send")]
pub fn gate_open_count() -> Result<(), No> {
    let app = running_app();
    let rights = [Right::Send, Right::Unattended].map(|r| r.capability().0);
    let no = match &app {
        _ if crate::drivers::uart::is_intercept_active() => No::Captured,
        Some(r) if rights.iter().any(|c| r.caps.contains(*c)) => return Ok(()),
        Some(_) => No::NoRight,
        None if agent_alone() => match approvals() {
            Ok(l) if l.agent_may_send() => return Ok(()),
            Ok(_) => No::NotApproved,
            Err(_) => No::Unreadable,
        },
        None => No::NoIdentity,
    };
    let nobody = if agent_alone() {
        audit_user(rules::AGENT_ID)
    } else {
        u32::MAX
    };
    let (user, digest) = app.map_or((nobody, rules::AGENT_DIGEST), |r| {
        (audit_user(r.script), r.digest)
    });
    refused(user, no, row_hash(&digest, Right::Send, ""));
    Err(no)
}

/// The name the call runs under.
#[must_use]
pub fn caller_name() -> String {
    running_app().map_or_else(|| rules::AGENT.into(), |r| r.name)
}

/// Count this call against the hour's limit.  Once per call, before anything
/// is asked of a server.
pub fn count(pass: Pass) -> Result<Counted, No> {
    let r = RATE
        .lock()
        .take(pass.script, pass.right, wallclock::monotonic_ms());
    match r {
        Ok(()) => Ok(Counted(pass)),
        Err(no) => {
            refused(pass.user, no, pass.hash);
            Err(no)
        }
    }
}

fn refused(user: u32, no: No, hash: u32) {
    let (what, again) = no.rows();
    note_refusal(Refusal {
        user,
        script: capability::current_script(),
        kind: Kind::Medical,
        what,
        again,
        hash,
    });
}

static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals::new());

fn refusal_row(r: Row) {
    let action = match r.kind {
        Kind::Medical => AuditAction::MedStream,
        Kind::Capability => AuditAction::CapabilityDeny,
    };
    audit_log(r.user, action, r.what, AuditResult::Denied, r.n);
}

/// The audit row of a refused call, or its place in the count of equal ones
/// (`refusals`).  A script may call in a loop, and nothing drains the queues
/// while it runs: 32 rows later the persisted chain had lost one for good.  Runs
/// in the console dispatcher, also below a script, never from a pump: file
/// writes are legal.  The row of a first refusal is in the file when this
/// returns: a power cut must not lose who was refused what.  There are few of
/// them (`refusals::HASHES`), and a call that is only counted writes nothing, or
/// the loop would drain the rows of others too.
pub fn note_refusal(r: Refusal) {
    let mut rows = Vec::new();
    let mut table = REFUSALS.lock();
    table.note(r, wallclock::monotonic_ms(), &mut |row| rows.push(row));
    drop(table);
    let (wrote, first) = (!rows.is_empty(), rows.iter().any(|row| row.first));
    rows.into_iter().for_each(refusal_row);
    if first {
        super::audit::flush_pending(super::audit::PENDING_CAP);
    }
    if wrote {
        super::audit::flush_if_pressured();
        super::logging::flush_if_pressured();
    }
}

/// From the service pump: writes counts that are a minute old.  Queues only.
pub fn refusals_tick() {
    let Some(mut table) = REFUSALS.try_lock() else {
        return;
    };
    // Empty on nearly every call, and then without a heap allocation.
    let mut rows = Vec::new();
    table.tick(wallclock::monotonic_ms(), &mut |row| rows.push(row));
    drop(table);
    rows.into_iter().for_each(refusal_row);
}

/// A script has ended: writes every count.  Queues only.
pub fn refusals_end() {
    let mut rows = Vec::new();
    let mut table = REFUSALS.lock();
    table.end(&mut |row| rows.push(row));
    drop(table);
    rows.into_iter().for_each(refusal_row);
}

/// What to tell the caller of [`gate`] or [`count`]: the reason and the next
/// step, under the name the call ran under.
#[must_use]
pub fn explain(no: No, right: Right, server: &str) -> String {
    let app = running_app();
    let name = app.as_ref().map_or(rules::AGENT, |r| r.name.as_str());
    no.message(name, right, server)
}

/// TEST ONLY: the gate from the console (`fault inject med-app-gate <right>
/// <server>`), and from inside the next script that runs (`med-app-probe`).
#[cfg(feature = "fault-injection")]
pub mod probe {
    use super::{explain, gate, Right, String};
    use core::sync::atomic::{AtomicBool, Ordering};

    static ARMED: AtomicBool = AtomicBool::new(false);
    static WHAT: spin::Mutex<String> = spin::Mutex::new(String::new());

    pub fn arm(what: &str) {
        *WHAT.lock() = String::from(what);
        ARMED.store(true, Ordering::Release);
    }

    static DROP: spin::Mutex<String> = spin::Mutex::new(String::new());

    /// The console is busy while a release panel is open, so an Admin's
    /// `medical app remove` at that moment is played by this.
    pub fn drop_at_question(app: &str) {
        *DROP.lock() = String::from(app);
    }

    /// A clinician has signed in at the panel.
    pub fn at_question() {
        let app = core::mem::take(&mut *DROP.lock());
        if !app.is_empty() {
            let _ = super::remove(&app, None, None);
        }
    }

    /// From the VM hook: a script is on the stack.
    pub fn tick() {
        if ARMED.load(Ordering::Relaxed) && ARMED.swap(false, Ordering::AcqRel) {
            let what = WHAT.lock().clone();
            run(&what);
        }
    }

    pub fn run(what: &str) {
        let (word, server) = what.split_once(' ').unwrap_or((what, ""));
        let mut uart = crate::drivers::uart::Uart::new();
        let Some(right) = Right::from_word(word) else {
            return uart.write_line("fault: usage: med-app-gate|-probe <right> <server>");
        };
        uart.write_line(&match gate(right, server) {
            Ok(p) => alloc::format!("fault: med-app-gate pass user={:#x}", p.user()),
            Err(no) => alloc::format!(
                "fault: med-app-gate refused - {}",
                explain(no, right, server)
            ),
        });
    }
}
