//! Agent loop settings and trace ring (2026-12-17): the kernel glue around
//! the pure leaf `agent_loop.rs`.
//!
//! Settings (mode + budget) live in `/etc/agentic/loop.conf`, a kernel-only
//! file (`fs_write_policy::KERNEL_ONLY_WRITE_FILES`).  They are loaded
//! lazily on first use (2026-12-18, final review item 4, rules in
//! `agent_loop::decide_load`): no file = the defaults (step mode); a file
//! that exists but is unreadable or invalid = loop OFF with one status
//! note; a file system that is not ready = the defaults for that call
//! only, read again next time.  Never fatal.  A change is a configuration
//! change (resource `agentic/loop`; SOC 2 CC8.1, ISO 27001 A.8.32) and the
//! caller (the console verb) has already refused an agent origin - and
//! written a Denied row for it through [`audit_denied`].  The trace ring
//! keeps the last four finished runs, RAM only.

use alloc::collections::VecDeque;
use alloc::string::String;

use spin::Mutex;

use crate::kernel::agent_loop::{self, Mode, SavedRead, Settings, TraceEntry};
use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::{console_log, crypto, fs};

pub const CONF_PATH: &str = "/etc/agentic/loop.conf";
const TRACE_CAP: usize = 4;

struct State {
    loaded: bool,
    settings: Settings,
    trace: VecDeque<TraceEntry>,
    /// `agent loop bench`'s mode for its own run (2026-12-18, eval task 3):
    /// RAM only, never saved, not a configuration change.  The bench sets
    /// it per mode and a drop guard clears it on every exit path.
    mode_override: Option<Mode>,
    /// Runs pushed since boot (wrapping): the bench tells "this line left
    /// a trace" from "trace(0) is still the previous line's".
    pushed: u32,
}

static STATE: Mutex<State> = Mutex::new(State {
    loaded: false,
    settings: Settings::DEFAULT,
    trace: VecDeque::new(),
    mode_override: None,
    pushed: 0,
});

/// `what` names the value (`mode=plan`, `steps=9`) so a row can be matched
/// with the change it records; `user_id` is the no-user sentinel
/// `u32::MAX` as in `startup_cli.rs` (0 is a real user id).  Both
/// 2026-12-18, final review items 6 and 7.
fn log_audit(result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::ConfigChange,
        resource: "agentic/loop",
        result,
        data_hash: crypto::crc32(what.as_bytes()),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

/// Agent-origin refusal of `agent loop mode|budget` (2026-12-18, final
/// review item 5): a Denied `ConfigChange` row, the same shape `startup_cli`
/// writes for an agent.
pub fn audit_denied(what: &str) {
    log_audit(AuditResult::Denied, what);
}

/// Read the saved settings once it is decided (see the module doc).
/// Callable any number of times; until a decision latches, every call
/// reads again.
pub fn load() {
    if STATE.lock().loaded {
        return;
    }
    // Read the file outside the lock (EFS2 calls may be slow).  A serialized
    // file is under 64 bytes; one that does not fit the buffer is not ours.
    let mut buf = [0u8; 128];
    let read = match fs::resolve_path(CONF_PATH) {
        Ok(None) => SavedRead::NoFile,
        Err(_) => SavedRead::NotReady,
        Ok(Some(_)) => match fs::read_file_path(CONF_PATH, &mut buf) {
            Ok(n) => SavedRead::Text(&buf[..n]),
            Err(_) => SavedRead::Unreadable,
        },
    };
    let d = agent_loop::decide_load(read);
    {
        let mut st = STATE.lock();
        if st.loaded {
            return;
        }
        st.settings = d.settings;
        st.loaded = d.latch;
    }
    if d.note {
        console_log::status_note("loop: settings file invalid, loop off");
    }
}

/// The settings in force: the saved ones, with the bench's mode override
/// (if any) as `mode`.
#[must_use]
pub fn settings() -> Settings {
    load();
    let st = STATE.lock();
    let mut s = st.settings;
    if let Some(m) = st.mode_override {
        s.mode = m;
    }
    s
}

/// The saved settings, never the override: a change is computed from
/// these, so a `budget` typed during a bench can never save the bench's
/// mode.
fn saved() -> Settings {
    load();
    STATE.lock().settings
}

/// `agent loop bench` only (2026-12-18): run the loop in `m` until called
/// with `None`.  Not saved, not audited (the bench's own journal row says
/// which modes it ran).
pub fn set_mode_override(m: Option<Mode>) {
    STATE.lock().mode_override = m;
}

fn save(s: &Settings) -> bool {
    let text: String = agent_loop::serialize_settings(s);
    if let Ok(None) = fs::resolve_path("/etc/agentic") {
        let _ = fs::create_dir_path("/etc/agentic");
    }
    fs::upsert_file_path(CONF_PATH, text.as_bytes()).is_ok()
}

fn commit(next: Settings, what: &str) -> Result<(), &'static str> {
    if !save(&next) {
        log_audit(AuditResult::Failure, what);
        return Err("cannot save");
    }
    {
        // Saved = decided: a load that had not latched yet (file system not
        // ready at the first look) must not re-read over this change.
        let mut st = STATE.lock();
        st.settings = next;
        st.loaded = true;
    }
    log_audit(AuditResult::Success, what);
    Ok(())
}

pub fn set_mode(m: Mode) -> Result<(), &'static str> {
    let mut next = saved();
    next.mode = m;
    commit(next, &alloc::format!("mode={}", mode_word(m)))
}

pub fn set_budget_key(key: &str, n: u32) -> Result<(), &'static str> {
    let mut next = saved();
    agent_loop::set_budget(&mut next.budget, key, n)?;
    commit(next, &alloc::format!("{key}={n}"))
}

pub fn push_trace(t: TraceEntry) {
    let mut st = STATE.lock();
    if st.trace.len() == TRACE_CAP {
        st.trace.pop_back();
    }
    st.trace.push_front(t);
    st.pushed = st.pushed.wrapping_add(1);
}

/// Runs pushed so far (wrapping); see `State::pushed`.
#[must_use]
pub fn trace_pushed() -> u32 {
    STATE.lock().pushed
}

/// `n` = 0 is the last run.
#[must_use]
pub fn trace(n: usize) -> Option<TraceEntry> {
    STATE.lock().trace.get(n).cloned()
}

#[must_use]
pub fn mode_word(m: Mode) -> &'static str {
    match m {
        Mode::Plan => "plan",
        Mode::Step => "step",
        Mode::Auto => "auto",
        Mode::Off => "off",
    }
}

#[must_use]
pub fn parse_mode(w: &str) -> Option<Mode> {
    match w {
        "plan" => Some(Mode::Plan),
        "step" => Some(Mode::Step),
        "auto" => Some(Mode::Auto),
        "off" => Some(Mode::Off),
        _ => None,
    }
}
