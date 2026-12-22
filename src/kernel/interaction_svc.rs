//! Interaction log — kernel glue (2026-12-09; UCF LOG-007).  The record
//! format, the flow table and every rule about what may appear in a row live
//! in the pure leaf `interaction_log.rs`; this file owns the queue, the
//! file and the hooks.
//!
//! Recording ([`emit`] and the helpers built on it) is allocation-free and
//! takes a bounded try-lock, so it is safe from any task context — the TCP
//! byte paths, the audit chain, the inference wrapper.  A row that cannot be
//! queued is counted (`log io stats`), never waited for.  Nothing here does
//! filesystem I/O except [`flush`], [`init`] and the `log io` readers, which
//! run where the other log drains run (main-loop service task, console
//! dispatcher) because EFS2 has no lock of its own.
//!
//! Rows hold metadata only — see the leaf for why and how that is enforced.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::kernel::audit;
use crate::kernel::fs;
use crate::kernel::interaction_log as il;
use crate::kernel::interaction_text as it;
pub use il::{Dir, Outcome};

pub const LOG_PATH: &str = "/var/log/interaction.log";
const LOG_PREV_PATH: &str = "/var/log/interaction.log.1";
/// One rotated generation is kept, so the two files hold up to ~512 KiB —
/// about 2 500 rows.  The event log's 14 KiB would turn over within minutes
/// of ordinary network use.
const ROTATE_BYTES: usize = 256 * 1024;
const QUEUE_CAP: usize = 128;
const FLOW_SLOTS: usize = 32;
const SWEEP_PERIOD_MS: u64 = 1_000;
/// Formatted rows held in memory while the file cannot be written.  Past
/// this the queue is no longer drained, so it overflows and the overflow is
/// counted and reported by a loss row — the chain in the file never skips.
const PENDING_CAP: usize = 64 * 1024;

/// Spin-then-give-up lock.  The kernel is cooperative on the primary core,
/// so contention means re-entry (an interrupt, or a hook reached from inside
/// another hook); waiting would deadlock, so the caller drops and counts.
struct TryLocked<T> {
    busy: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `value` is only reached through `try_with`, which holds `busy`.
unsafe impl<T> Sync for TryLocked<T> {}

impl<T> TryLocked<T> {
    const fn new(value: T) -> Self {
        Self {
            busy: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    fn try_with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut spins = 0u32;
        while self.busy.swap(true, Ordering::Acquire) {
            spins += 1;
            if spins > 4_096 {
                return None;
            }
            core::hint::spin_loop();
        }
        // SAFETY: `busy` is held, so this is the only reference.
        let r = f(unsafe { &mut *self.value.get() });
        self.busy.store(false, Ordering::Release);
        Some(r)
    }
}

struct Queue {
    buf: [il::Record; QUEUE_CAP],
    head: usize,
    len: usize,
}

static QUEUE: TryLocked<Queue> = TryLocked::new(Queue {
    buf: [il::Record::new(Dir::Local, Outcome::Info); QUEUE_CAP],
    head: 0,
    len: 0,
});
static FLOWS: TryLocked<il::FlowTable<FLOW_SLOTS>> = TryLocked::new(il::FlowTable::new());

type Anchor = (&'static str, Outcome, il::LineHash);

/// Chain state of the file; touched only by `init` and `flush`.
struct FileState {
    /// Hash of the newest formatted row (it may still be in `pending`).
    prev: il::LineHash,
    seq: u64,
    /// Hash of the newest row that IS in the file.
    disk_prev: il::LineHash,
    /// Rows formatted and chained but not yet in the file: the batch being
    /// written, or — after a failed write — everything waiting for the
    /// store to come back (bounded by `PENDING_CAP`).
    pending: String,
    pending_rows: u64,
    /// Model rows in `pending`; their audit anchors are written only once
    /// the rows are on disk.
    pending_anchors: Vec<Anchor>,
    health: il::StoreHealth,
    loss: il::LossLedger,
}
static FILE: TryLocked<FileState> = TryLocked::new(FileState {
    prev: [0; il::HASH_BYTES],
    seq: 0,
    disk_prev: [0; il::HASH_BYTES],
    pending: String::new(),
    pending_rows: 0,
    pending_anchors: Vec::new(),
    health: il::StoreHealth::new(),
    loss: il::LossLedger::new(),
});

/// Boot number stamped on every row (`boot=`): the last row's value in the
/// file plus one, so it counts the boots this file has seen.
static BOOT: AtomicU32 = AtomicU32::new(0);
/// Last request number issued, and the one in force now (0 = none).
static REQ_LAST: AtomicU32 = AtomicU32::new(0);
static REQ_ACTIVE: AtomicU32 = AtomicU32::new(0);

static READY: AtomicBool = AtomicBool::new(false);
static EMITTED: AtomicU64 = AtomicU64::new(0);
static PERSISTED: AtomicU64 = AtomicU64::new(0);
/// Rows overwritten in a full queue before the flush reached them.
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// Rows lost because the queue lock was held (re-entry).
static CONTENDED: AtomicU64 = AtomicU64::new(0);
/// Writes to the file that failed (the rows wait in memory, see `flush`).
static APPEND_FAILURES: AtomicU64 = AtomicU64::new(0);
/// Last failed write (2026-12-11): `fs::FsError as u8 + 1`, 0 = none yet.
static LAST_FS_ERR: AtomicU8 = AtomicU8::new(0);
/// Repairs done since boot (`log io stats`).
static REPAIRS: AtomicU32 = AtomicU32::new(0);
/// The file system reported damage: no more writes until `log io retry`.
static HOLD_DAMAGED: AtomicBool = AtomicBool::new(false);
/// A full-disk rotation already ran in this outage (security review
/// 2026-12-11): a rotation deletes the previous generation, so a card kept
/// full must not drain the log history one generation per retry.  At most
/// one per outage; cleared by the next successful write.
static ROTATED_THIS_OUTAGE: AtomicBool = AtomicBool::new(false);
static FILE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LAST_SWEEP_MS: AtomicU64 = AtomicU64::new(0);
/// Last retry of held rows (2026-12-10, see `pump`).
static LAST_RETRY_MS: AtomicU64 = AtomicU64::new(0);
/// How often held rows are retried while the file cannot be written.
const RETRY_PERIOD_MS: u64 = 2_000;
/// "No store works" (owner decision 2026-12-09: keep serving, FLAG it, hold
/// the rows in the temporary in-memory log).  Touched only by `flush`.
static STORE_FLAG: TryLocked<it::StoreFlag> = TryLocked::new(it::StoreFlag::new());
/// Retention passes run at most this often (each is bounded work).
const PURGE_PERIOD_MS: u64 = 60_000;

/// Rows per idle-window drain.  The other logs drain one row per window
/// because each row is its own commit; here a whole batch is one commit.
pub const IDLE_FLUSH_ROWS: usize = 16;

/// Counters for `log io stats`.
pub struct Stats {
    pub emitted: u64,
    pub persisted: u64,
    pub dropped: u64,
    pub contended: u64,
    pub append_failures: u64,
    pub queued: usize,
    pub flows: usize,
    pub unmatched_bytes: u64,
    pub seq: u64,
    pub boot: u32,
    /// Last request number issued this boot.
    pub req: u32,
    /// Bytes of formatted rows waiting in memory for the file.
    pub pending_bytes: usize,
    /// The last write to the file failed.
    pub store_failing: bool,
    /// Times the file stopped accepting writes since boot.
    pub store_outages: u32,
    /// No store took the last batch: the device runs on the temporary log.
    pub flagged: bool,
    /// Times that happened since boot.
    pub flag_times: u32,
    /// Sealed text records queued since boot / lost to a full text buffer.
    pub text_records: u64,
    pub text_lost: u64,
}

pub fn stats() -> Stats {
    let (flows, unmatched_bytes) = FLOWS
        .try_with(|t| (t.live(), t.unmatched))
        .unwrap_or((0, 0));
    let file = FILE
        .try_with(|f| (f.seq, f.pending.len(), f.health.failing, f.health.outages))
        .unwrap_or((0, 0, false, 0));
    Stats {
        emitted: EMITTED.load(Ordering::Relaxed),
        persisted: PERSISTED.load(Ordering::Relaxed),
        dropped: DROPPED.load(Ordering::Relaxed),
        contended: CONTENDED.load(Ordering::Relaxed),
        append_failures: APPEND_FAILURES.load(Ordering::Relaxed),
        queued: QUEUE.try_with(|q| q.len).unwrap_or(0),
        flows,
        unmatched_bytes,
        seq: file.0,
        boot: BOOT.load(Ordering::Relaxed),
        req: REQ_LAST.load(Ordering::Relaxed),
        pending_bytes: file.1,
        store_failing: file.2,
        store_outages: file.3,
        flagged: STORE_FLAG.try_with(|f| f.raised).unwrap_or(false),
        flag_times: STORE_FLAG.try_with(|f| f.times).unwrap_or(0),
        text_records: TEXT_RECORDS.load(Ordering::Relaxed),
        text_lost: TEXT_LOST.load(Ordering::Relaxed),
    }
}

fn sha(data: &[u8]) -> [u8; 32] {
    crate::kernel::crypto::sha256(data)
}

/// Queue one row.  Stamps the time; never blocks, never allocates.
pub fn emit(mut rec: il::Record) {
    let up_ms = crate::kernel::wallclock::monotonic_ms();
    rec.up_ms = up_ms;
    if let Some(a) = crate::kernel::wallclock::anchor() {
        rec.unix_s = a.unix_ms_at(up_ms) / 1_000;
        rec.tq = a.quality.as_str();
    }
    EMITTED.fetch_add(1, Ordering::Relaxed);
    let pushed = QUEUE.try_with(|q| {
        if q.len == QUEUE_CAP {
            // Full: the oldest row gives way (same policy as the event log).
            q.head = (q.head + 1) % QUEUE_CAP;
            q.len -= 1;
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        let idx = (q.head + q.len) % QUEUE_CAP;
        q.buf[idx] = rec;
        q.len += 1;
    });
    if pushed.is_none() {
        CONTENDED.fetch_add(1, Ordering::Relaxed);
    }
}

/// One operator line being handled.  Every row the model, agent and console
/// hooks write while it lives carries its number (`req=`), so `log io
/// req=<n>` reads one whole turn back.  Nested lines the operator's line
/// causes (a re-run, a `watch` tick) get their own number and the outer one
/// is restored when they end.
pub struct RequestScope {
    outer: u32,
}

pub fn request_scope() -> RequestScope {
    let n = REQ_LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    RequestScope {
        outer: REQ_ACTIVE.swap(n, Ordering::Relaxed),
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        REQ_ACTIVE.store(self.outer, Ordering::Relaxed);
    }
}

/// Stamp the request in force and who the row is for.
fn tag(r: &mut il::Record) {
    r.req = REQ_ACTIVE.load(Ordering::Relaxed);
    r.org = if agent_origin() {
        il::Origin::Agent
    } else if r.req != 0 {
        il::Origin::Operator
    } else {
        il::Origin::Kernel
    };
}

fn actor_field(agent: bool) -> il::Field<16> {
    il::Field::new(if agent { "agent" } else { "operator" })
}

/// Is the code that is running now acting for the agent (a model-authored
/// script or plan step) rather than for a line the operator typed?
fn agent_origin() -> bool {
    crate::kernel::python::script_origin_is_agent()
}

/// One local inference, start to finish.  `model` is the pack's file name,
/// `role` the slot that ran it (`primary`, `planner`, `coder`); `sum` is the
/// CRC32 of the prompt — the same value the `llm_inference` audit row
/// carries, so the two can be matched.  `error` = the engine's error label.
#[allow(clippy::too_many_arguments)]
pub fn llm_local(
    model: &str,
    role: &str,
    prompt_bytes: usize,
    answer_bytes: usize,
    prompt_tokens: usize,
    generated_tokens: usize,
    ms: u64,
    sum: u32,
    error: Option<&str>,
) {
    let mut r = il::Record::new(
        Dir::Local,
        if error.is_some() {
            Outcome::Fail
        } else {
            Outcome::Ok
        },
    );
    r.chan = il::Field::new("llm-local");
    r.actor = actor_field(agent_origin());
    let _ = write!(r.what, "{role}:{model}");
    r.note = il::Field::new(error.unwrap_or("done"));
    r.tx = prompt_bytes as u64;
    r.rx = answer_bytes as u64;
    r.tin = u32::try_from(prompt_tokens).unwrap_or(u32::MAX);
    r.tout = u32::try_from(generated_tokens).unwrap_or(u32::MAX);
    r.ms = u32::try_from(ms).unwrap_or(u32::MAX);
    r.sum = sum;
    tag(&mut r);
    emit(r);
}

/// How one successful local call was produced: `path` is the accelerator
/// state the engine reports (`hardware`, `emulated`, `unavailable`),
/// `tin` / `tout` = prompt tokens reused from a cached prefix / computed,
/// `ms` = time spent generating.  Follows the call's own row.
pub fn llm_generation(role: &str, path: &str, reused: usize, computed: usize, decode_ms: u64) {
    let mut r = il::Record::new(Dir::Local, Outcome::Info);
    r.chan = il::Field::new("llm-step");
    r.actor = actor_field(agent_origin());
    let _ = write!(r.what, "{role}:generation");
    r.note = il::Field::new(path);
    r.tin = u32::try_from(reused).unwrap_or(u32::MAX);
    r.tout = u32::try_from(computed).unwrap_or(u32::MAX);
    r.ms = u32::try_from(decode_ms).unwrap_or(u32::MAX);
    tag(&mut r);
    emit(r);
}

/// A model was loaded, unloaded or failed to load.  `role` is the slot,
/// `model` the pack's file name, `note` the event (`load`, `unload`).
pub fn llm_lifecycle(role: &str, model: &str, note: &str, ok: bool) {
    let mut r = il::Record::new(Dir::Local, if ok { Outcome::Ok } else { Outcome::Fail });
    r.chan = il::Field::new("llm-model");
    r.actor = actor_field(agent_origin());
    let _ = write!(r.what, "{role}:{model}");
    r.note = il::Field::new(note);
    tag(&mut r);
    emit(r);
}

/// One real-time detection session, written when `detect off` ends it
/// (2026-12-09).  Counts only: frames captured / detected / dropped and the
/// total boxes published, never a box, a frame or a coordinate.  `model` is
/// the model file's base name, `source` the frame source.
pub fn detect_session(
    model: &str,
    source: &str,
    captured: u64,
    detected: u64,
    dropped: u64,
    boxes: u64,
    ms: u64,
) {
    let mut r = il::Record::new(Dir::Local, Outcome::Ok);
    r.chan = il::Field::new("detect");
    r.actor = actor_field(agent_origin());
    let _ = write!(r.what, "{source}:{model}");
    r.note = il::Field::new("session");
    r.rx = captured;
    r.tx = detected;
    r.tin = u32::try_from(dropped).unwrap_or(u32::MAX);
    r.tout = u32::try_from(boxes).unwrap_or(u32::MAX);
    r.ms = u32::try_from(ms).unwrap_or(u32::MAX);
    tag(&mut r);
    emit(r);
}

/// One console or SSH command line, written by the dispatcher.  `verb` is
/// the command word (`il::console_verb`: a known command name, else `chat`),
/// `sum` the CRC32 of the line as in the matching audit row (0 for a
/// secret-bearing verb).  Never the line itself.
pub fn console_command(verb: &str, user_id: u32, sum: u32) {
    let mut r = il::Record::new(Dir::In, Outcome::Ok);
    r.chan = il::Field::new("console");
    if user_id == 0 || user_id == u32::MAX {
        r.actor = actor_field(agent_origin());
    } else {
        let _ = write!(r.actor, "user{user_id}");
    }
    r.what = il::Field::new(verb);
    r.note = il::Field::new("command");
    r.sum = sum;
    tag(&mut r);
    emit(r);
}

/// A plan, skill, workflow or `dag run` started: `kind` is the executor's
/// label (`agent-plan`, `agent-skill-run`, `dag-run`), `steps` the count.
pub fn run_begin(kind: &str, steps: usize) {
    let mut r = il::Record::new(Dir::Local, Outcome::Info);
    r.chan = il::Field::new("agent");
    r.actor = il::Field::new("agent");
    r.what = il::Field::new(kind);
    r.note = il::Field::new("start");
    r.tin = u32::try_from(steps).unwrap_or(u32::MAX);
    tag(&mut r);
    emit(r);
}

/// One attempt at one step.  `verb` is the first word of the command that
/// ran (`il::step_verb`) — arguments are never passed here.
pub fn run_step(kind: &str, verb: &str, ok: bool, ms: u64) {
    let mut r = il::Record::new(Dir::Local, if ok { Outcome::Ok } else { Outcome::Fail });
    r.chan = il::Field::new("agent");
    r.actor = il::Field::new("agent");
    let _ = write!(r.what, "{kind}:{verb}");
    r.note = il::Field::new("step");
    r.ms = u32::try_from(ms).unwrap_or(u32::MAX);
    tag(&mut r);
    emit(r);
}

/// The run ended: how many steps ended ok, failed and were skipped.
pub fn run_end(kind: &str, ok: usize, failed: usize, skipped: usize, ms: u64) {
    let mut r = il::Record::new(
        Dir::Local,
        if failed == 0 {
            Outcome::Ok
        } else {
            Outcome::Fail
        },
    );
    r.chan = il::Field::new("agent");
    r.actor = il::Field::new("agent");
    r.what = il::Field::new(kind);
    let _ = write!(r.note, "ok{ok}/fail{failed}/skip{skipped}");
    r.ms = u32::try_from(ms).unwrap_or(u32::MAX);
    tag(&mut r);
    emit(r);
}

/// An agent event that has a name but no counts: a skill or workflow being
/// run by name (`what` = `skill:<name>`), a tool a policy refused (`what` =
/// the tool, `note` = the refusal code).  Names are registry identifiers.
pub fn agent_note(what: &str, note: &str, outcome: Outcome) {
    let mut r = il::Record::new(Dir::Local, outcome);
    r.chan = il::Field::new("agent");
    r.actor = il::Field::new("agent");
    r.what = il::Field::new(what);
    r.note = il::Field::new(note);
    tag(&mut r);
    emit(r);
}

/// One remote model call.  `host` is the endpoint's host name, `kind` the
/// call shape (`chat`, `stream`, `vision`); `error` = the stage that failed,
/// `denied` = refused before anything left the device (HIPAA gate).
#[allow(clippy::too_many_arguments)]
pub fn llm_remote(
    host: &str,
    model: &str,
    kind: &str,
    prompt_bytes: usize,
    answer_bytes: usize,
    ms: u64,
    sum: u32,
    error: Option<&str>,
    denied: bool,
) {
    let outcome = match (denied, error) {
        (true, _) => Outcome::Denied,
        (false, Some(_)) => Outcome::Fail,
        (false, None) => Outcome::Ok,
    };
    let mut r = il::Record::new(Dir::Out, outcome);
    r.chan = il::Field::new("llm-remote");
    r.peer = il::Field::new(host);
    r.actor = actor_field(agent_origin());
    let _ = write!(r.what, "{kind}:{model}");
    r.note = il::Field::new(error.unwrap_or("done"));
    r.tx = prompt_bytes as u64;
    r.rx = answer_bytes as u64;
    r.ms = u32::try_from(ms).unwrap_or(u32::MAX);
    r.sum = sum;
    tag(&mut r);
    emit(r);
}

/// A one-off event on a channel that has no byte counts (a device plugged
/// in, a link that came up).
pub fn event(chan: &str, dir: Dir, peer: &str, what: &str, note: &str, outcome: Outcome) {
    let mut r = il::Record::new(dir, outcome);
    r.chan = il::Field::new(chan);
    r.peer = il::Field::new(peer);
    r.actor = il::Field::new("kernel");
    r.what = il::Field::new(what);
    r.note = il::Field::new(note);
    emit(r);
}

/// A USB device answered its device descriptor on host controller `hc`.
pub fn usb_attach(hc: &str, vid: u16, pid: u16) {
    let mut r = il::Record::new(Dir::In, Outcome::Ok);
    r.chan = il::Field::new("usb");
    let _ = write!(r.peer, "{vid:04x}:{pid:04x}");
    r.actor = il::Field::new("kernel");
    r.what = il::Field::new(hc);
    r.note = il::Field::new("attach");
    emit(r);
}

/// A Bluetooth link came up, went away or was paired (2026-12-19): the
/// peer's address and the event, never a value read from it.
#[cfg(feature = "bluetooth")]
pub fn bt_link(peer: &str, what: &'static str) {
    let mut r = il::Record::new(Dir::Out, Outcome::Ok);
    r.chan = il::Field::new("bt");
    r.peer = il::Field::new(peer);
    r.actor = il::Field::new("operator");
    r.what = il::Field::new("le");
    r.note = il::Field::new(what);
    emit(r);
}

/// Called by `AuditLog::log` for every audit row: the ones that are an
/// exchange with the outside world (sign-ins, console commands, exports,
/// USB, sensors' safety link, agent tool runs, policy denials) get a mirror
/// row here, so this log is complete on its own.  `data_hash` is copied as
/// `sum` — it is already a digest, never data.
pub fn mirror_audit(action: u8, user_id: u32, resource: &str, result: u8, data_hash: u32) {
    let Some((chan, dir)) = il::audit_mirror(action, resource) else {
        return;
    };
    let outcome = match result {
        0 => Outcome::Ok,
        2 => Outcome::Denied,
        _ => Outcome::Fail,
    };
    let mut r = il::Record::new(dir, outcome);
    r.chan = il::Field::new(chan);
    match user_id {
        0 => r.actor = il::Field::new("kernel"),
        u32::MAX => r.actor = il::Field::new("system"),
        n => {
            let _ = write!(r.actor, "user{n}");
        }
    }
    r.what = il::Field::new(resource);
    r.note = il::Field::new("audit");
    r.sum = data_hash;
    // Local channels (agent, settings, apps) belong to the line that caused
    // them; a sign-in or a network refusal arriving meanwhile does not.
    if dir == Dir::Local {
        tag(&mut r);
    }
    emit(r);
}

// ── Transport flows ─────────────────────────────────────────────────────────

fn touched(t: il::Touch) {
    if let Some(f) = t.evicted {
        emit(f.record(Some(il::CloseWhy::Evicted)));
    }
    if let Some(f) = t.opened {
        emit(f.record(None));
    }
}

/// A TCP connection started: `Dir::In` once an inbound handshake completed,
/// `Dir::Out` when the SYN of an outbound connect was built.
pub fn tcp_open(dir: Dir, peer: [u8; 4], peer_port: u16, local_port: u16) {
    let now = crate::kernel::wallclock::monotonic_ms();
    if let Some(t) =
        FLOWS.try_with(|tbl| tbl.open(now, il::PROTO_TCP, dir, peer, peer_port, local_port))
    {
        touched(t);
    }
}

/// Payload bytes moved on a TCP connection or a UDP exchange.  Hot path:
/// one bounded scan of the flow table, no row unless a UDP flow starts.
pub fn net_bytes(proto: u8, peer: [u8; 4], peer_port: u16, local_port: u16, rx: usize, tx: usize) {
    if rx == 0 && tx == 0 {
        return;
    }
    let now = crate::kernel::wallclock::monotonic_ms();
    if let Some(t) = FLOWS.try_with(|tbl| {
        tbl.bytes(
            now, proto, peer, peer_port, local_port, rx as u64, tx as u64,
        )
    }) {
        touched(t);
    }
}

/// Service tick (every main-loop service run, cheap): once a second close
/// the flows that ended, and drain the queue early when it is half full so
/// a burst cannot overwrite rows.  Task context only.
pub fn pump() {
    let now = crate::kernel::wallclock::monotonic_ms();
    let last = LAST_SWEEP_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= SWEEP_PERIOD_MS {
        LAST_SWEEP_MS.store(now, Ordering::Relaxed);
        // Closed flows are collected first and emitted after the table lock
        // is released, so the two locks are never held together here.
        let mut closed: [Option<il::Record>; FLOW_SLOTS] = [None; FLOW_SLOTS];
        let mut n = 0usize;
        let _ = FLOWS.try_with(|tbl| {
            tbl.sweep(
                now,
                |f| match crate::kernel::net::conn_liveness(f.peer, f.peer_port, f.local_port) {
                    0 => il::Liveness::Gone,
                    1 => il::Liveness::Pending,
                    _ => il::Liveness::Up,
                },
                |f, why| {
                    if n < FLOW_SLOTS {
                        closed[n] = Some(f.record(Some(why)));
                        n += 1;
                    }
                },
            );
        });
        for rec in closed.into_iter().flatten() {
            emit(rec);
        }
    }
    if QUEUE.try_with(|q| q.len).unwrap_or(0) >= QUEUE_CAP / 2 {
        flush(QUEUE_CAP);
    }
    // Held rows are retried on their own clock (operator, 2026-12-10: "it
    // should retry writing after errors").  The regular drain only runs in
    // an idle window with no recent I/O, so during a camera stream or
    // network traffic a failed write waited - board: one outage, two
    // attempts, rows held for minutes.  One append every RETRY_PERIOD_MS
    // while rows are held; when it succeeds the held rows go out first and
    // the "writable again" notice is printed (`flush`).
    if now.saturating_sub(LAST_RETRY_MS.load(Ordering::Relaxed)) >= RETRY_PERIOD_MS
        && FILE.try_with(|f| !f.pending.is_empty()).unwrap_or(false)
        && !crate::kernel::cli::console_input_pending()
    {
        LAST_RETRY_MS.store(now, Ordering::Relaxed);
        flush(0);
    }
    // Retention (vendor setting, 2026-12-09): erase what is older than the
    // limit from the raw regions.  Needs a set clock; bounded per pass.
    let days = settings().retention_days;
    if days != 0 && now.saturating_sub(LAST_PURGE_MS.load(Ordering::Relaxed)) >= PURGE_PERIOD_MS {
        LAST_PURGE_MS.store(now, Ordering::Relaxed);
        let unix = unix_now();
        if unix != 0 {
            for region in [Region::Backup, Region::Collector] {
                regions::purge(region, unix, days);
            }
        }
    }
}

// ── Raw regions: backup and collector ───────────────────────────────────────

/// State of a raw region for `log io stats`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupStatus {
    /// This build has no raw-region code (feature `io-log-backup` is off).
    NotBuilt,
    /// No marked region on this medium.
    NotReserved,
    Ok,
    Failing,
}

impl BackupStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotBuilt => "not-built",
            Self::NotReserved => "not-reserved",
            Self::Ok => "ok",
            Self::Failing => "FAILING",
        }
    }

    const fn usable(self) -> bool {
        matches!(self, Self::Ok | Self::Failing)
    }
}

/// The two raw regions (`interaction_backup.rs` is the layout of both).
/// BACKUP: the small fixed ring on the boot medium.  COLLECTOR: the
/// vendor-sized ring on vendor-designated storage (owner decision
/// 2026-12-09): the boot medium, an eMMC or an `NVMe` SSD, found by the
/// collector marker the vendor wrote (`io_collector_pick`, devices in
/// `io_store_dev`); nothing is written to an unmarked device.  Several
/// marked devices = one active, the rest standby (failover).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Backup,
    Collector,
}

impl Region {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Backup => "backup region",
            Self::Collector => "collector region",
        }
    }
}

/// Size and fill of a raw region for `log io stats`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RegionInfo {
    pub ring_sectors: u64,
    /// Sectors between the oldest kept and the newest written.
    pub held_sectors: u64,
    /// Sectors erased by retention since boot.
    pub purged: u64,
    /// Bytes the region refused, waiting to be written again.
    pub backlog: u64,
    /// Backlog bytes dropped because the outage outlasted the buffer.
    pub backlog_lost: u64,
}

#[cfg(not(feature = "io-log-backup"))]
mod regions {
    use super::{BackupStatus, Region, RegionInfo};
    pub const fn status(_: Region) -> BackupStatus {
        BackupStatus::NotBuilt
    }
    pub fn open(_: Region) -> Option<alloc::vec::Vec<alloc::string::String>> {
        None
    }
    pub fn append(_: Region, _bytes: &[u8], _written: u64) -> bool {
        false
    }
    pub fn for_each_line(_: Region, _each: impl FnMut(&str)) -> bool {
        false
    }
    pub fn purge(_: Region, _now: u64, _days: u32) -> u64 {
        0
    }
    pub fn info(_: Region) -> Option<RegionInfo> {
        None
    }
    pub fn collector_report(
        _each: impl FnMut(
            crate::kernel::io_collector_pick::Dev,
            &'static str,
            &'static str,
            u64,
            bool,
            bool,
        ),
    ) {
    }
    pub fn collector_switches() -> u32 {
        0
    }
}

/// Same calling context as the file: main-loop service task and console
/// dispatcher only — raw block I/O shares the driver with EFS2.
#[cfg(feature = "io-log-backup")]
mod regions {
    use super::{il, BackupStatus, Region, RegionInfo, TryLocked};
    use crate::kernel::interaction_backup as ib;
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::kernel::io_collector_pick::{self as pick, Dev, Verdict};
    use crate::kernel::io_store_dev as dev;

    #[cfg(all(feature = "soc-rk3588", not(feature = "kv-raw-region")))]
    compile_error!(
        "io-log-backup on RK3588 lives in the KV raw region's tail: enable kv-raw-region"
    );

    /// Newest rows handed back to `init` for refilling the log file.
    const RESTORE_CAP: usize = 192 * 1024;
    /// How far back from the newest sector `init` looks for those rows.
    const RESTORE_SECTORS: u64 = 1_024;
    const SCAN_CHUNK: usize = 64;
    /// Rings up to this size are read end to end at boot (the 8 MiB backup
    /// ring is); a larger one is entered through its checkpoint.
    const FULL_SCAN_SECTORS: u64 = 65_536;
    /// Sectors one retention pass may look at.
    const PURGE_BUDGET: u32 = 256;
    /// Bytes kept for a region that refuses writes (the temporary log).
    const BACKLOG_CAP: usize = 128 * 1024;

    struct State {
        /// The device the region is on.
        dev: Dev,
        /// LBA of the checkpoint sector; ring sector 0 is the next one.
        ckpt_lba: u64,
        /// Ring length in sectors.
        n: u64,
        ring: ib::Ring,
        /// Oldest sequence number still kept.
        floor: u64,
        /// `ring.seq()` when the checkpoint was last written.
        ckpt_seq: u64,
        health: il::StoreHealth,
        purged: u64,
        /// Bytes the device refused, written again (first) by the next
        /// append from the ring state before the failure — so an outage of
        /// this region leaves no hole once it is writable again.
        backlog: Vec<u8>,
        /// Backlog dropped because it outgrew `BACKLOG_CAP`.
        backlog_lost: u64,
        /// Refused batches in a row (collector failover).
        failover: pick::Failover,
    }

    impl State {
        const fn ring_lba(&self) -> u64 {
            self.ckpt_lba + 1
        }

        fn checkpoint(&mut self) {
            let sector = ib::encode_checkpoint(self.ring.newest(), self.floor, crc);
            if write(self.dev, self.ckpt_lba, &sector) {
                self.ckpt_seq = self.ring.seq();
            }
        }
    }

    static BACKUP: TryLocked<Option<State>> = TryLocked::new(None);
    static COLLECTOR: TryLocked<Option<State>> = TryLocked::new(None);

    fn slot(region: Region) -> &'static TryLocked<Option<State>> {
        match region {
            Region::Backup => &BACKUP,
            Region::Collector => &COLLECTOR,
        }
    }

    fn crc(data: &[u8]) -> u32 {
        crate::kernel::crypto::crc32(data)
    }

    /// Read whole sectors into `out` (a multiple of the sector size).
    fn read(d: Dev, lba: u64, out: &mut [u8]) -> bool {
        out.chunks_exact_mut(ib::SECTOR).zip(lba..).all(|(raw, l)| {
            <&mut [u8; ib::SECTOR]>::try_from(raw).is_ok_and(|s| dev::read(d, l, s))
        })
    }

    fn write(d: Dev, lba: u64, sector: &[u8; ib::SECTOR]) -> bool {
        !super::fault_regions_failing() && dev::write(d, lba, sector)
    }

    /// Verdict of every device at the last collector probe, for
    /// `log io collector`; `failed` = given up this boot (failover).
    struct Probe {
        verdicts: [Verdict; 3],
        bases: [u64; 3],
        failed: [bool; 3],
        active: Option<Dev>,
        switches: u32,
    }

    static PROBE: TryLocked<Probe> = TryLocked::new(Probe {
        verdicts: [Verdict::Absent; 3],
        bases: [0; 3],
        failed: [false; 3],
        active: None,
        switches: 0,
    });

    /// Sealing key id the collector marker must carry (zeros: no key).
    fn key_id() -> [u8; pick::KEY_ID_LEN] {
        if super::SEAL_PUB.is_empty() {
            [0; pick::KEY_ID_LEN]
        } else {
            pick::key_id(&crate::kernel::crypto::sha256(super::SEAL_PUB))
        }
    }

    /// First LBA of the collector region on `d`.
    fn collector_base(d: Dev) -> Option<u64> {
        let env = if d == Dev::Boot {
            option_env!("NEXUSAI_IO_COLLECTOR_LBA")
        } else {
            option_env!("NEXUSAI_IO_COLLECTOR_DEV_LBA")
        };
        match env {
            Some(v) => v.parse::<u64>().ok(),
            None if d == Dev::Boot => None,
            None => Some(pick::DEFAULT_DEV_LBA),
        }
    }

    /// Probe every device and judge its marker.
    fn probe_collectors() {
        dev::probe_all();
        let key = key_id();
        let mut verdicts = [Verdict::Absent; 3];
        let mut bases = [0u64; 3];
        for d in Dev::ALL {
            let Some(base) = collector_base(d) else {
                continue;
            };
            bases[d.index()] = base;
            let Some(cap) = dev::capacity(d) else {
                continue;
            };
            let mut first = [0u8; ib::SECTOR];
            verdicts[d.index()] = if dev::read(d, base, &mut first) {
                pick::judge(&first, base, Some(cap), &key)
            } else {
                Verdict::Unreadable
            };
        }
        let _ = PROBE.try_with(|p| {
            p.verdicts = verdicts;
            p.bases = bases;
        });
    }

    /// The device the collector should be on now.
    fn choose_collector() -> Option<(Dev, u64, u64)> {
        let (order, len) = pick::order(option_env!("NEXUSAI_IO_COLLECTOR_ORDER"));
        PROBE
            .try_with(|p| {
                let (d, sectors) = pick::pick(&order[..len], &p.verdicts, &p.failed)?;
                p.active = Some(d);
                Some((d, p.bases[d.index()], sectors))
            })
            .flatten()
    }

    /// One line per device for `log io collector`.
    pub fn collector_report(
        mut each: impl FnMut(Dev, &'static str, &'static str, u64, bool, bool),
    ) {
        let Some((verdicts, bases, failed, active)) =
            PROBE.try_with(|p| (p.verdicts, p.bases, p.failed, p.active))
        else {
            return;
        };
        for d in Dev::ALL {
            let i = d.index();
            let sectors = match verdicts[i] {
                Verdict::Marked(n) => n,
                _ => 0,
            };
            let _ = bases;
            each(
                d,
                dev::describe(d),
                verdicts[i].label(),
                sectors,
                active == Some(d),
                failed[i],
            );
        }
    }

    pub fn collector_switches() -> u32 {
        PROBE.try_with(|p| p.switches).unwrap_or(0)
    }

    /// First LBA of the region and whether the kernel may write the marker
    /// itself.  The backup region on the 5B is the tail of the KV raw
    /// region, whose reservation by the image build already proves no model
    /// pack is there, so the kernel may claim it.  Anywhere else — and for
    /// the collector always — the build names the LBA and the marker must
    /// already be on the medium.
    fn locate(region: Region) -> Option<(Dev, u64, bool, Option<u64>)> {
        match region {
            Region::Backup => {
                #[cfg(feature = "kv-raw-region")]
                {
                    let kv = crate::kernel::llm_engine::kv_raw_region_base_checked()?;
                    Some((
                        Dev::Boot,
                        ib::base_in_kv_region(kv, crate::kernel::kv_raw_region::REGION_SECTORS),
                        true,
                        None,
                    ))
                }
                #[cfg(not(feature = "kv-raw-region"))]
                {
                    let lba = option_env!("NEXUSAI_IO_BACKUP_LBA")?.parse::<u64>().ok()?;
                    Some((Dev::Boot, lba, false, None))
                }
            }
            Region::Collector => {
                let (d, lba, sectors) = choose_collector()?;
                Some((d, lba, false, Some(sectors)))
            }
        }
    }

    pub fn status(region: Region) -> BackupStatus {
        match slot(region).try_with(|s| s.as_ref().map(|st| st.health.failing)) {
            Some(Some(true)) => BackupStatus::Failing,
            Some(Some(false)) => BackupStatus::Ok,
            _ => BackupStatus::NotReserved,
        }
    }

    pub fn info(region: Region) -> Option<RegionInfo> {
        slot(region)
            .try_with(|s| {
                s.as_ref().map(|st| RegionInfo {
                    ring_sectors: st.n,
                    held_sectors: (st.ring.newest() + 1).saturating_sub(st.floor),
                    purged: st.purged,
                    backlog: st.backlog.len() as u64,
                    backlog_lost: st.backlog_lost,
                })
            })
            .flatten()
    }

    /// The valid sector at `seq`'s place, when it holds exactly `seq`.
    fn sector_at(d: Dev, ring_lba: u64, n: u64, seq: u64) -> Option<([u8; ib::SECTOR], usize)> {
        let mut sector = [0u8; ib::SECTOR];
        if !read(d, ring_lba + ib::index_of(seq, n), &mut sector) {
            return None;
        }
        match ib::decode_sector(&sector, crc) {
            Some((got, used)) if got == seq => Some((sector, used)),
            _ => None,
        }
    }

    /// Hand out whole lines from sector `from` to `newest`.
    fn walk(d: Dev, ring_lba: u64, n: u64, from: u64, newest: u64, mut each: impl FnMut(&str)) {
        if newest == 0 || from > newest {
            return;
        }
        let mut reader = ib::LineReader::new(from > 1);
        let mut chunk: Vec<u8> = alloc::vec![0u8; SCAN_CHUNK * ib::SECTOR];
        let mut seq = from;
        while seq <= newest {
            let index = ib::index_of(seq, n);
            // As many consecutive sectors as fit before the ring wraps.
            let count = usize::try_from((newest - seq + 1).min(n - index))
                .unwrap_or(SCAN_CHUNK)
                .min(SCAN_CHUNK);
            let buf = &mut chunk[..count * ib::SECTOR];
            let ok = read(d, ring_lba + index, buf);
            for (k, raw) in buf.chunks_exact(ib::SECTOR).enumerate() {
                let sector: &[u8; ib::SECTOR] = raw.try_into().unwrap_or(&[0; ib::SECTOR]);
                match ib::decode_sector(sector, crc) {
                    Some((got, used)) if ok && got == seq + k as u64 => {
                        reader.feed(ib::sector_data(sector, used), &mut each);
                        if ib::breaks_after(used, got, newest) {
                            reader.gap();
                        }
                    }
                    _ => reader.gap(),
                }
            }
            seq += count as u64;
        }
    }

    fn scan(d: Dev, ring_lba: u64, n: u64) -> Option<ib::Scan> {
        let mut scan = ib::Scan::new();
        let mut chunk: Vec<u8> = alloc::vec![0u8; SCAN_CHUNK * ib::SECTOR];
        let mut index = 0u64;
        while index < n {
            let count = usize::try_from(n - index)
                .unwrap_or(SCAN_CHUNK)
                .min(SCAN_CHUNK);
            let buf = &mut chunk[..count * ib::SECTOR];
            if !read(d, ring_lba + index, buf) {
                return None;
            }
            for (k, raw) in buf.chunks_exact(ib::SECTOR).enumerate() {
                if let Ok(sector) = <&[u8; ib::SECTOR]>::try_from(raw) {
                    scan.feed(index + k as u64, n, sector, crc);
                }
            }
            index += count as u64;
        }
        Some(scan)
    }

    /// `(newest, floor)` of the ring: through the checkpoint when the ring
    /// is large and the checkpoint is good, else by reading all of it.
    fn find(d: Dev, ckpt_lba: u64, n: u64) -> Option<(u64, u64)> {
        let ring_lba = ckpt_lba + 1;
        let mut sector = [0u8; ib::SECTOR];
        let ckpt = if read(d, ckpt_lba, &mut sector) {
            ib::decode_checkpoint(&sector, crc)
        } else {
            None
        };
        let (newest, floor) = match ckpt {
            Some((start, floor)) if n > FULL_SCAN_SECTORS => (
                ib::walk_forward(start, n, |seq| sector_at(d, ring_lba, n, seq).is_some()),
                floor,
            ),
            _ => {
                let found = scan(d, ring_lba, n)?;
                (found.newest, ckpt.map_or(0, |c| c.1).max(found.oldest))
            }
        };
        Some((newest, floor.max(newest.saturating_sub(n - 1)).max(1)))
    }

    /// Find the region, check it is ours, find the end of the ring.
    /// Returns the newest ROWS it holds (oldest first, at most
    /// `RESTORE_CAP` bytes) — `None` when there is no usable region.
    pub fn open(region: Region) -> Option<Vec<String>> {
        if region == Region::Collector {
            probe_collectors();
        }
        open_on(region, Vec::new())
    }

    /// Open the region on the device `locate` names; `backlog` = bytes a
    /// failed collector still owed (written first).
    fn open_on(region: Region, backlog: Vec<u8>) -> Option<Vec<String>> {
        let (d, base, may_claim, judged) = locate(region)?;
        // The collector's marker was judged by `probe_collectors`.
        let sectors = if let Some(s) = judged {
            s
        } else {
            let mut first = [0u8; ib::SECTOR];
            if !read(d, base, &mut first) {
                return None;
            }
            let s = match ib::marker_sectors(&first) {
                Some(s) if s == ib::REGION_SECTORS => s,
                None if may_claim && write(d, base, &ib::marker_sector(ib::REGION_SECTORS)) => {
                    ib::REGION_SECTORS
                }
                _ => return None,
            };
            if dev::capacity(d).is_none_or(|cap| base.saturating_add(s) > cap) {
                return None;
            }
            s
        };
        let ckpt_lba = base + 1;
        let ring_lba = ckpt_lba + 1;
        let n = sectors - ib::HEAD_SECTORS;
        let (newest, floor) = find(d, ckpt_lba, n)?;
        // A newest sector that cannot be read back is treated as full: the
        // writer opens the next one instead of overwriting what is there.
        let ring = match (newest, sector_at(d, ring_lba, n, newest)) {
            (0, _) => ib::Ring::resume(n, 0, &[]),
            (_, Some((sector, used))) => {
                ib::Ring::resume(n, newest, ib::sector_data(&sector, used))
            }
            (_, None) => ib::Ring::resume(n, newest + 1, &[]),
        };
        let mut lines: Vec<String> = Vec::new();
        let mut bytes = 0usize;
        let from = floor.max(newest.saturating_sub(RESTORE_SECTORS));
        walk(d, ring_lba, n, from, newest, |line| {
            if !line.starts_with("io seq=") {
                return;
            }
            bytes += line.len() + 1;
            lines.push(String::from(line));
            while bytes > RESTORE_CAP && !lines.is_empty() {
                bytes -= lines.remove(0).len() + 1;
            }
        });
        let ckpt_seq = ring.seq();
        let _ = slot(region).try_with(|s| {
            *s = Some(State {
                dev: d,
                ckpt_lba,
                n,
                ring,
                floor,
                ckpt_seq,
                health: il::StoreHealth::new(),
                purged: 0,
                backlog,
                backlog_lost: 0,
                failover: pick::Failover::new(),
            });
        });
        Some(lines)
    }

    /// Append lines, stamped `written` (unix seconds, 0 = clock unset).
    /// `true` = the device took every sector.  One console line per outage
    /// and per recovery.
    pub fn append(region: Region, bytes: &[u8], written: u64) -> bool {
        let done = slot(region).try_with(|s| {
            let st = s.as_mut()?;
            let ring_lba = st.ring_lba();
            let d = st.dev;
            let before = st.ring.clone();
            let ok = if st.backlog.is_empty() {
                st.ring.append(bytes, written, crc, |index, sector| {
                    write(d, ring_lba + index, sector)
                })
            } else {
                st.backlog.extend_from_slice(bytes);
                let backlog = core::mem::take(&mut st.backlog);
                let ok = st.ring.append(&backlog, written, crc, |index, sector| {
                    write(d, ring_lba + index, sector)
                });
                st.backlog = backlog;
                if ok {
                    st.backlog.clear();
                }
                ok
            };
            if !ok {
                // Back to where the ring was: the next append writes the
                // same sectors again, now with everything since.
                st.ring = before;
                if st.backlog.is_empty() {
                    st.backlog.extend_from_slice(bytes);
                }
                if st.backlog.len() > BACKLOG_CAP {
                    st.backlog_lost += st.backlog.len() as u64;
                    st.backlog.clear();
                }
            }
            // The wrap overwrites the oldest sectors: the floor follows.
            st.floor = st.floor.max(st.ring.seq().saturating_sub(st.n - 1));
            if st.ring.seq().saturating_sub(st.ckpt_seq) >= ib::CHECKPOINT_EVERY {
                st.checkpoint();
            }
            #[cfg(feature = "board-local-llm")]
            let ok = ok && (d != Dev::Boot || crate::drivers::blk_dwmmc::flush().is_ok());
            // A collector that keeps refusing is given up for a standby;
            // what it still owed goes with the switch.
            let give_up = region == Region::Collector && st.failover.record(ok);
            let owed = if give_up {
                let mut owed = core::mem::take(&mut st.backlog);
                if owed.is_empty() {
                    owed.extend_from_slice(bytes);
                }
                Some((d, owed))
            } else {
                None
            };
            Some((ok, st.health.on_write(ok), owed))
        });
        let Some(Some((ok, notice, owed))) = done else {
            return false;
        };
        if let Some((from, owed)) = owed {
            return switch_collector(from, owed, written);
        }
        let mut uart = crate::drivers::uart::Uart::new();
        match notice {
            Some(il::StoreNotice::Failed) => {
                for part in ["interaction log: cannot write the ", region.label()] {
                    for b in part.bytes() {
                        uart.write_byte(b);
                    }
                }
                uart.write_line("");
            }
            Some(il::StoreNotice::Recovered) => {
                for part in ["interaction log: writable again: the ", region.label()] {
                    for b in part.bytes() {
                        uart.write_byte(b);
                    }
                }
                uart.write_line("");
            }
            None => {}
        }
        ok
    }

    /// Retention: erase the oldest sectors last written more than `days`
    /// before `now` (unix seconds).  Bounded work per call; returns how many
    /// sectors were erased.  The sector being filled is never touched.
    pub fn purge(region: Region, now: u64, days: u32) -> u64 {
        slot(region)
            .try_with(|s| {
                let Some(st) = s.as_mut() else {
                    return 0;
                };
                let (d, ring_lba, n) = (st.dev, st.ring_lba(), st.n);
                let before = st.floor;
                let mut erased = 0u64;
                for _ in 0..PURGE_BUDGET {
                    if st.floor >= st.ring.seq() {
                        break;
                    }
                    // A gap holds nothing to keep.
                    if let Some((sector, _)) = sector_at(d, ring_lba, n, st.floor) {
                        if !ib::expired(ib::sector_written(&sector), now, days)
                            || !write(d, ring_lba + ib::index_of(st.floor, n), &[0; ib::SECTOR])
                        {
                            break;
                        }
                        erased += 1;
                    }
                    st.floor += 1;
                }
                if st.floor != before {
                    st.checkpoint();
                }
                st.purged += erased;
                erased
            })
            .unwrap_or(0)
    }

    /// Every whole line in the ring, oldest first.  `false` = no region.
    pub fn for_each_line(region: Region, each: impl FnMut(&str)) -> bool {
        let Some(Some((d, ring_lba, n, floor, newest))) = slot(region).try_with(|s| {
            s.as_ref()
                .map(|st| (st.dev, st.ring_lba(), st.n, st.floor, st.ring.newest()))
        }) else {
            return false;
        };
        walk(d, ring_lba, n, floor, newest, each);
        true
    }

    /// The device the collector is on now.
    pub fn collector_dev() -> Option<Dev> {
        slot(Region::Collector)
            .try_with(|s| s.as_ref().map(|st| st.dev))
            .flatten()
    }

    /// Give up the collector on `from` and open the next marked device;
    /// `owed` (the bytes `from` never took) is written there first.  A
    /// `collector-switch` row says so.  `true` = the new device took them.
    fn switch_collector(from: Dev, owed: Vec<u8>, written: u64) -> bool {
        let _ = PROBE.try_with(|p| {
            p.failed[from.index()] = true;
            p.active = None;
            p.switches += 1;
        });
        let _ = slot(Region::Collector).try_with(|s| *s = None);
        // A break line (the rows in between are on `from`), then this
        // boot's key lines before any text, then what `from` owed.
        let mut carried = Vec::new();
        carried.extend_from_slice(il::BREAK_PREFIX.as_bytes());
        carried.extend_from_slice(b"from=");
        carried.extend_from_slice(from.name().as_bytes());
        carried.push(b'\n');
        carried.extend_from_slice(super::text_key_lines().as_bytes());
        carried.extend_from_slice(&owed);
        let opened = open_on(Region::Collector, carried).is_some();
        let to = collector_dev();
        super::note_collector_switch(from, to);
        let mut uart = crate::drivers::uart::Uart::new();
        for part in [
            "interaction log: collector on ",
            from.name(),
            " gave up; now on ",
            to.map_or("no device (temporary log)", Dev::name),
        ] {
            for b in part.bytes() {
                uart.write_byte(b);
            }
        }
        uart.write_line("");
        // Push what was owed now rather than with the next batch.
        opened && append(Region::Collector, &[], written)
    }
}

pub fn backup_status() -> BackupStatus {
    regions::status(Region::Backup)
}

pub fn region_status(region: Region) -> BackupStatus {
    regions::status(region)
}

pub fn region_info(region: Region) -> Option<RegionInfo> {
    regions::info(region)
}

/// Every storage device the collector may live on, with its verdict:
/// `(device, where it was found, verdict, region sectors, active, given up)`.
pub fn collector_report(
    each: impl FnMut(crate::kernel::io_collector_pick::Dev, &'static str, &'static str, u64, bool, bool),
) {
    regions::collector_report(each);
}

pub fn collector_switches() -> u32 {
    regions::collector_switches()
}

/// The `collector-switch` row: the collector left `from` for `to` (none =
/// no marked device is left; the flag and temporary log take over).
#[cfg_attr(not(feature = "io-log-backup"), allow(dead_code))]
fn note_collector_switch(
    from: crate::kernel::io_collector_pick::Dev,
    to: Option<crate::kernel::io_collector_pick::Dev>,
) {
    let mut r = loss_record(0);
    r.outcome = if to.is_some() {
        Outcome::Info
    } else {
        Outcome::Fail
    };
    r.note = il::Field::new("collector-switch");
    r.what = il::Field::new(from.name());
    r.what.push_str("-to-");
    r.what
        .push_str(to.map_or("none", crate::kernel::io_collector_pick::Dev::name));
    emit(r);
}

/// TEST ONLY (feature `fault-injection`): every write to a raw region fails
/// while this is set (`fault inject io-log-store-fail`) — with the file
/// failing too, that is the "no store works" state.
#[cfg(feature = "fault-injection")]
static FAULT_REGIONS_FAIL: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "fault-injection")]
pub fn fault_fail_regions(on: bool) {
    FAULT_REGIONS_FAIL.store(on, Ordering::Release);
}

#[cfg_attr(not(feature = "io-log-backup"), allow(dead_code))]
fn fault_regions_failing() -> bool {
    #[cfg(feature = "fault-injection")]
    {
        FAULT_REGIONS_FAIL.load(Ordering::Acquire)
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        false
    }
}

// ── Settings and text capture (level 3) ─────────────────────────────────────

const CONF_PATH: &str = "/etc/agentic/iolog.conf";
/// Audit resource of a settings change.
const AUDIT_RES_CONFIG: &str = "io-log/config";
/// Sealed text lines waiting for the next flush, and — while the region
/// they go to refuses writes — the temporary log for text.
const TEXT_CAP: usize = 256 * 1024;
const HPKE_INFO: &[u8] = b"nexusai interaction-log text v1";

/// The vendor's ML-KEM-768 public key (raw 1184 bytes), baked by `build.rs`
/// from `NEXUSAI_IO_LOG_SEAL_PUBKEY`; empty when the build names none.
const SEAL_PUB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/io_log_seal_pub.bin"));

static SETTINGS: TryLocked<it::Settings> = TryLocked::new(it::Settings::DEFAULT);
/// Channels text is captured on right now: bit per `TextChan::ALL` index.
/// 0 while the level is below 3, no key is baked, the key was refused or no
/// raw region exists — the hooks read only this.
static TEXT_MASK: AtomicU32 = AtomicU32::new(0);
static KEY_REFUSED: AtomicBool = AtomicBool::new(false);
static TEXT_RECORDS: AtomicU64 = AtomicU64::new(0);
static TEXT_LOST: AtomicU64 = AtomicU64::new(0);
static LAST_PURGE_MS: AtomicU64 = AtomicU64::new(0);

struct TextState {
    ctx: Option<crate::kernel::hpke::HpkeSenderContext>,
    /// HPKE sequence number of the next sealed part.
    seq: u64,
    /// Number of the next text record this boot.
    id: u64,
    lines: String,
    loss: il::LossLedger,
}

static TEXT: TryLocked<TextState> = TryLocked::new(TextState {
    ctx: None,
    seq: 0,
    id: 0,
    lines: String::new(),
    loss: il::LossLedger::new(),
});

/// Build-time defaults (`NEXUSAI_IO_LOG_LEVEL`, `_CHANNELS`,
/// `_RETENTION_DAYS`); a value that does not parse is ignored.
fn baked_settings() -> it::Settings {
    let mut s = it::Settings::DEFAULT;
    if let Some(v) = option_env!("NEXUSAI_IO_LOG_LEVEL") {
        let _ = s.set_level(v);
    }
    if let Some(v) = option_env!("NEXUSAI_IO_LOG_CHANNELS") {
        let _ = s.set_channels(v);
    }
    if let Some(v) = option_env!("NEXUSAI_IO_LOG_RETENTION_DAYS") {
        let _ = s.set_retention(v);
    }
    s
}

pub fn settings() -> it::Settings {
    SETTINGS.try_with(|s| *s).unwrap_or(it::Settings::DEFAULT)
}

/// Why text is or is not being captured (`log io config`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStatus {
    /// Level 1: metadata only.
    Off,
    /// Level 3 asked for, but this build carries no sealing key.
    NoKey,
    /// The baked key is not a valid ML-KEM-768 public key.
    BadKey,
    /// No raw region to write to (text never goes to the log file).
    NoRegion,
    On,
}

impl TextStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::NoKey => "off(no-sealing-key-in-this-build)",
            Self::BadKey => "off(sealing-key-refused)",
            Self::NoRegion => "off(no-raw-region)",
            Self::On => "on",
        }
    }
}

/// Where text records go: the collector when there is one, else the backup
/// region.  Never the log file.
fn text_region() -> Option<Region> {
    [Region::Collector, Region::Backup]
        .into_iter()
        .find(|&r| regions::status(r).usable())
}

pub fn text_status() -> TextStatus {
    if settings().level < it::LEVEL_TEXT {
        TextStatus::Off
    } else if SEAL_PUB.len() != 1184 {
        TextStatus::NoKey
    } else if KEY_REFUSED.load(Ordering::Relaxed) {
        TextStatus::BadKey
    } else if text_region().is_none() {
        TextStatus::NoRegion
    } else {
        TextStatus::On
    }
}

fn refresh_text_mask() {
    let s = settings();
    let mut mask = 0u32;
    if text_status() == TextStatus::On {
        for (i, c) in it::TextChan::ALL.into_iter().enumerate() {
            if s.captures(c) {
                mask |= 1 << i;
            }
        }
    }
    TEXT_MASK.store(mask, Ordering::Release);
}

fn load_settings() {
    let mut buf = [0u8; 256];
    let loaded = fs::read_file_path(CONF_PATH, &mut buf)
        .ok()
        .and_then(|n| core::str::from_utf8(&buf[..n]).ok())
        .and_then(|text| it::Settings::parse(text, baked_settings()).ok())
        .unwrap_or_else(baked_settings);
    let _ = SETTINGS.try_with(|s| *s = loaded);
    refresh_text_mask();
}

/// Change one setting (`level`, `channels`, `retention`), save it, audit
/// it under `user_id`.  Console dispatcher only (filesystem I/O).  The
/// caller must have signed in an Admin; an agent-origin call is refused
/// here as well, whatever the caller checked.
pub fn configure(key: &str, value: &str, user_id: u32) -> Result<(), &'static str> {
    if agent_origin() {
        return Err("refused for the agent (operator only)");
    }
    let mut next = settings();
    match key {
        "level" => next.set_level(value)?,
        "channels" => next.set_channels(value)?,
        "retention" => next.set_retention(value)?,
        _ => return Err("settings: level, channels, retention"),
    }
    let mut text = String::new();
    next.write(&mut text);
    let _ = fs::create_dir_path("/etc");
    let _ = fs::create_dir_path("/etc/agentic");
    let _ = fs::delete_path(CONF_PATH);
    let saved = fs::create_file_path(CONF_PATH, text.as_bytes()).is_ok();
    audit::audit_log(
        user_id,
        audit::AuditAction::ConfigChange,
        AUDIT_RES_CONFIG,
        if saved {
            audit::AuditResult::Success
        } else {
            audit::AuditResult::Failure
        },
        crate::kernel::crypto::crc32(text.as_bytes()),
    );
    if !saved {
        return Err("the setting could not be saved");
    }
    let _ = SETTINGS.try_with(|s| *s = next);
    refresh_text_mask();
    Ok(())
}

/// Level 3: capture one piece of content — `parts` joined are the text.
/// `kind` is a fixed word (`prompt`, `answer`, `command`, `step`,
/// `reason`).  The text is sealed here, to the vendor's public key, before
/// it is queued: nothing on this device can read it back, and what waits in
/// memory for the next flush is already ciphertext.  A no-op unless the
/// settings ask for this channel and a key and a raw region exist.
///
/// Task context only (it allocates): the console dispatcher, the inference
/// wrappers, the plan executor.  Never from an interrupt or a byte path.
pub fn text(chan: it::TextChan, kind: &str, parts: &[&[u8]]) {
    let bit = it::TextChan::ALL
        .iter()
        .position(|&c| c == chan)
        .unwrap_or(0);
    if TEXT_MASK.load(Ordering::Acquire) & (1 << bit) == 0 || !READY.load(Ordering::Acquire) {
        return;
    }
    // Never seal a sign-in or a credential-bearing line (security review
    // 2026-12-09): agent steps and journal reasons bypass the console's
    // own history filter.
    if it::carries_sign_in(parts) {
        return;
    }
    let Ok(key) = <&[u8; 1184]>::try_from(SEAL_PUB) else {
        return;
    };
    let boot = BOOT.load(Ordering::Relaxed);
    let req = REQ_ACTIVE.load(Ordering::Relaxed);
    let queued = TEXT.try_with(|t| {
        if t.lines.len() >= TEXT_CAP {
            return false;
        }
        if t.ctx.is_none() {
            // The key is checked without the panicking path first: a bad
            // key in the build must switch capture off, not stop the boot.
            let mut coins = [0u8; 32];
            crate::kernel::rng::getrandom(&mut coins);
            if crate::kernel::tls_pqc::encapsulate_mlkem768(key, &coins).is_none() {
                KEY_REFUSED.store(true, Ordering::Relaxed);
                return false;
            }
            let ctx = crate::kernel::hpke::setup_base_s(key, HPKE_INFO);
            let chunks = ctx.enc.chunks(it::KEY_PART);
            let total = chunks.len();
            let start = t.lines.len();
            for (i, chunk) in chunks.enumerate() {
                it::key_header(&mut t.lines, boot, i + 1, total);
                t.lines.push_str(" d=");
                it::base64(&mut t.lines, chunk);
                t.lines.push('\n');
            }
            let key = String::from(&t.lines[start..]);
            let _ = KEY_LINES.try_with(|k| *k = key);
            t.ctx = Some(ctx);
        }
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let total = it::parts_for(len);
        t.id += 1;
        let id = t.id;
        let mut bytes = parts.iter().flat_map(|p| p.iter().copied());
        let mut plain = [0u8; it::PART_PLAIN];
        for part in 1..=total {
            let mut used = 0usize;
            while used < it::PART_PLAIN {
                let Some(b) = bytes.next() else { break };
                plain[used] = b;
                used += 1;
            }
            let start = t.lines.len();
            it::text_header(
                &mut t.lines,
                boot,
                req,
                chan,
                kind,
                id,
                len,
                part,
                total,
                t.seq,
            );
            let sealed = t
                .ctx
                .as_ref()
                .map(|ctx| ctx.seal_seq(t.seq, &t.lines.as_bytes()[start..], &plain[..used]));
            t.seq += 1;
            t.lines.push_str(" d=");
            it::base64(&mut t.lines, sealed.as_deref().unwrap_or(&[]));
            t.lines.push('\n');
        }
        // The plain copy on this stack frame does not outlive the call.
        plain.fill(0);
        true
    });
    match queued {
        Some(true) => {
            TEXT_RECORDS.fetch_add(1, Ordering::Relaxed);
        }
        _ => {
            if KEY_REFUSED.load(Ordering::Relaxed) {
                refresh_text_mask();
            } else {
                TEXT_LOST.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Write the sealed text lines to their region.  While that region refuses
/// writes they stay in memory (bounded by `TEXT_CAP`; records past it are
/// counted and reported by a `text-lost` row).
fn text_flush(written: u64) {
    let Some(region) = text_region() else {
        return;
    };
    let lost = TEXT_LOST.load(Ordering::Relaxed);
    let new_loss = TEXT.try_with(|t| {
        // A refused write is kept by the region's own backlog and written
        // again from there, so the lines leave this buffer either way.
        if !t.lines.is_empty() {
            regions::append(region, t.lines.as_bytes(), written);
            t.lines.clear();
        }
        t.loss.take_new(lost)
    });
    if let Some(Some(n)) = new_loss {
        let mut r = loss_record(n);
        r.note = il::Field::new("text-lost");
        emit(r);
    }
}

/// This boot's `txkey` lines, kept so a collector that takes over after a
/// failover gets them too — its text could not be opened otherwise (found
/// by `make test-interaction-collector`, 2026-12-09).  Its own lock: the
/// switch runs inside `text_flush`, which holds `TEXT`.
static KEY_LINES: TryLocked<String> = TryLocked::new(String::new());

/// This boot's `txkey` lines (empty before the first text record).
#[cfg_attr(not(feature = "io-log-backup"), allow(dead_code))]
fn text_key_lines() -> String {
    KEY_LINES.try_with(|k| k.clone()).unwrap_or_default()
}

fn unix_now() -> u64 {
    crate::kernel::wallclock::anchor().map_or(0, |a| {
        a.unix_ms_at(crate::kernel::wallclock::monotonic_ms()) / 1_000
    })
}

// ── File ────────────────────────────────────────────────────────────────────

/// Open the file and pick the chain up where the previous boot left it
/// (`prev` and `seq` of the last complete line).  After `logging::init`.
pub fn init() {
    let _ = fs::create_dir_path("/var");
    let _ = fs::create_dir_path("/var/log");
    let size = if let Ok((_, size)) = fs::stat_path(LOG_PATH) {
        usize::try_from(size).unwrap_or(usize::MAX)
    } else {
        let _ = fs::create_file_path(LOG_PATH, b"");
        0
    };
    FILE_BYTES.store(size, Ordering::Relaxed);
    let mut tail = [0u8; il::MAX_LINE + 64];
    let window = size.min(tail.len());
    let mut last_boot = 0u32;
    if window > 0 {
        if let Ok(n) = fs::read_file_chunk_path(LOG_PATH, size - window, &mut tail[..window]) {
            let text = core::str::from_utf8(&tail[..n]).unwrap_or("");
            // Only a line that ends in '\n' is complete.
            let last = text
                .rsplit_once('\n')
                .map_or("", |(head, _)| head.rsplit('\n').next().unwrap_or(""));
            if let Some(h) = il::hash_of_line(last) {
                let seq = il::field(last, "seq")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                // Format-1 rows carry no `boot=`: the first boot that writes
                // format 2 into such a file is boot 1.
                last_boot = il::field(last, "boot")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                let _ = FILE.try_with(|f| {
                    f.prev = h;
                    f.disk_prev = h;
                    f.seq = seq;
                });
            }
        }
    }
    // Layered store: rows the backup region holds and the file does not —
    // the file was lost (a re-keyed or formatted volume), or writes to it
    // failed before the last reboot — are put back, in order, before this
    // boot adds its own.
    // Both raw regions are opened; the collector (the vendor's long store)
    // is preferred for the refill, the backup ring covers a build without it.
    let backup_rows = regions::open(Region::Backup);
    let collector_rows = regions::open(Region::Collector);
    if let Some(lines) = collector_rows.filter(|l| !l.is_empty()).or(backup_rows) {
        let held = FILE.try_with(|f| (f.seq != 0).then_some(f.disk_prev));
        let start = match held.flatten() {
            Some(h) => lines
                .iter()
                .position(|l| il::hash_of_line(l) == Some(h))
                .map(|i| i + 1),
            None => Some(0),
        };
        if let Some(missing) = start.and_then(|i| lines.get(i..)).filter(|m| !m.is_empty()) {
            let mut text = String::new();
            for line in missing {
                text.push_str(line);
                text.push('\n');
            }
            let last = &missing[missing.len() - 1];
            if let (Some(h), true) = (
                il::hash_of_line(last),
                fs::append_file_path(LOG_PATH, text.as_bytes()).is_ok(),
            ) {
                FILE_BYTES.fetch_add(text.len(), Ordering::Relaxed);
                last_boot = il::field(last, "boot")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(last_boot);
                let seq = il::field(last, "seq")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let _ = FILE.try_with(|f| {
                    f.prev = h;
                    f.disk_prev = h;
                    f.seq = seq;
                });
                let mut note = String::new();
                let _ = write!(
                    note,
                    "interaction log: {} row(s) restored from the raw regions",
                    missing.len()
                );
                crate::kernel::console_log::status_note(&note);
            }
        }
    }
    BOOT.store(last_boot.wrapping_add(1).max(1), Ordering::Relaxed);
    load_settings();
    READY.store(true, Ordering::Release);
    event(
        "log",
        Dir::Local,
        "-",
        "interaction-log",
        "boot",
        Outcome::Info,
    );
}

fn rotate(prev: il::LineHash) {
    let _ = fs::delete_path(LOG_PREV_PATH);
    let _ = fs::rename_path(LOG_PATH, LOG_PREV_PATH);
    let _ = fs::create_file_path(LOG_PATH, b"");
    FILE_BYTES.store(0, Ordering::Relaxed);
    // The head of the file that just rotated out goes into the audit chain,
    // so cutting that file's tail later is detectable.
    audit::audit_log(
        u32::MAX,
        audit::AuditAction::Interaction,
        il::AUDIT_RES_ROTATE,
        audit::AuditResult::Success,
        il::anchor_word(prev),
    );
}

/// TEST ONLY (feature `fault-injection`, never in a shipped image): writes
/// to the log file fail while this is set (`fault inject io-log-file-fail`).
#[cfg(feature = "fault-injection")]
static FAULT_FILE_FAIL: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "fault-injection")]
pub fn fault_fail_file(on: bool) {
    FAULT_FILE_FAIL.store(on, Ordering::Release);
}

fn fault_file_failing() -> bool {
    #[cfg(feature = "fault-injection")]
    {
        FAULT_FILE_FAIL.load(Ordering::Acquire)
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        false
    }
}

/// Which kind of fault a file-system error is (see `il::WriteFault`).
fn classify(e: fs::FsError) -> il::WriteFault {
    use fs::FsError as E;
    match e {
        E::NotFound => il::WriteFault::Missing,
        E::NoBlockSpace | E::NoInodeSpace | E::NoDirentSpace | E::FileTooLarge => {
            il::WriteFault::Full
        }
        E::NotInitialized | E::UnsupportedBackend => il::WriteFault::NotReady,
        E::Corrupted => il::WriteFault::Damaged,
        _ => il::WriteFault::Other,
    }
}

const FS_ERRORS: [fs::FsError; 17] = {
    use fs::FsError as E;
    [
        E::NotInitialized,
        E::InvalidInode,
        E::NotDirectory,
        E::AlreadyExists,
        E::NameTooLong,
        E::NoInodeSpace,
        E::NoDirentSpace,
        E::NoBlockSpace,
        E::FileTooLarge,
        E::NotFile,
        E::BufferTooSmall,
        E::Corrupted,
        E::NotFound,
        E::NotEmpty,
        E::InvalidPath,
        E::OutOfRange,
        E::UnsupportedBackend,
    ]
};

/// The last write error, as (fs error name, fault), if any.
pub fn last_write_error() -> Option<(&'static str, il::WriteFault)> {
    let v = LAST_FS_ERR.load(Ordering::Relaxed);
    let e = *FS_ERRORS.get(usize::from(v).checked_sub(1)?)?;
    Some((fs::fs_error_name(e), classify(e)))
}

/// Repairs since boot, and whether writes are held for damage.
pub fn repair_state() -> (u32, bool) {
    (
        REPAIRS.load(Ordering::Relaxed),
        HOLD_DAMAGED.load(Ordering::Relaxed),
    )
}

/// `log io retry`: lift a damage hold and try at the next pump.
pub fn release_hold() {
    HOLD_DAMAGED.store(false, Ordering::Relaxed);
    LAST_RETRY_MS.store(0, Ordering::Relaxed);
}

/// Append to the log file, repairing what can be repaired (2026-12-11,
/// operator: "cover all possible errors").  Missing file -> recreate it
/// (and `/var/log`) and retry once; full -> rotate (drops the previous
/// generation, at most ONCE per outage) and retry once; not mounted / other -> keep the rows for the
/// retry clock; damaged -> hold until `log io retry`.  Each repair is a row.
fn write_file(file: &mut FileState) -> bool {
    if fault_file_failing() || HOLD_DAMAGED.load(Ordering::Relaxed) {
        return false;
    }
    let first = match fs::append_file_path(LOG_PATH, file.pending.as_bytes()) {
        Ok(()) => {
            ROTATED_THIS_OUTAGE.store(false, Ordering::Relaxed);
            return true;
        }
        Err(e) => e,
    };
    LAST_FS_ERR.store(first as u8 + 1, Ordering::Relaxed);
    let repair = il::repair_for(classify(first));
    match repair {
        il::Repair::Recreate => {
            let _ = fs::create_dir_path("/var/log");
            let _ = fs::create_file_path(LOG_PATH, b"");
            FILE_BYTES.store(0, Ordering::Relaxed);
        }
        // Once per outage; after that a full card only holds the rows
        // (flagged, printed, retried) - freeing space is the operator's call.
        il::Repair::Rotate => {
            if ROTATED_THIS_OUTAGE.swap(true, Ordering::Relaxed) {
                return false;
            }
            rotate(file.disk_prev);
        }
        il::Repair::Retry => return false,
        il::Repair::Hold => {
            HOLD_DAMAGED.store(true, Ordering::Relaxed);
            crate::drivers::uart::Uart::new().write_line(
                "interaction log: the file system reports damage - rows are held, nothing more is written; check with `fs status`, then `log io retry`",
            );
            return false;
        }
    }
    REPAIRS.fetch_add(1, Ordering::Relaxed);
    let mut r = loss_record(0);
    r.outcome = Outcome::Info;
    r.note = il::Field::new(match repair {
        il::Repair::Recreate => "store-recreated",
        _ => "store-rotated-full",
    });
    emit(r);
    match fs::append_file_path(LOG_PATH, file.pending.as_bytes()) {
        Ok(()) => {
            ROTATED_THIS_OUTAGE.store(false, Ordering::Relaxed);
            true
        }
        Err(e) => {
            LAST_FS_ERR.store(e as u8 + 1, Ordering::Relaxed);
            false
        }
    }
}

fn format_row(file: &mut FileState, rec: &il::Record) {
    // The boot number is stamped here, not in `emit`: rows queued before
    // `init` read the file are from this boot too.
    let mut stamped = *rec;
    stamped.boot = BOOT.load(Ordering::Relaxed);
    let rec = &stamped;
    let utc_buf = (rec.unix_s != 0).then(|| crate::kernel::time_civil::iso8601_utc(rec.unix_s));
    let utc = utc_buf
        .as_ref()
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("unset");
    file.seq = file.seq.wrapping_add(1);
    file.prev = il::format_line(&mut file.pending, file.seq, utc, rec, file.prev, sha);
    file.pending.push('\n');
    file.pending_rows += 1;
    if let Some(resource) = il::audit_anchor(rec.chan.as_str()) {
        file.pending_anchors
            .push((resource, rec.outcome, file.prev));
    }
}

/// A row that says rows are missing: `rx` = how many never reached the
/// queue or were overwritten in it since the last such row.
fn loss_record(lost: u64) -> il::Record {
    let up_ms = crate::kernel::wallclock::monotonic_ms();
    let mut r = il::Record::new(Dir::Local, Outcome::Fail);
    r.up_ms = up_ms;
    if let Some(a) = crate::kernel::wallclock::anchor() {
        r.unix_s = a.unix_ms_at(up_ms) / 1_000;
        r.tq = a.quality.as_str();
    }
    r.chan = il::Field::new("log");
    r.actor = il::Field::new("kernel");
    r.what = il::Field::new("interaction-log");
    r.note = il::Field::new("rows-lost");
    r.rx = lost;
    r
}

/// Write up to `max` queued rows to the file as ONE append — each EFS2
/// append is a synchronous commit to the boot medium on the main loop
/// (2026-11-03 typing-lag note in main.rs), so a burst costs one commit, not
/// one per row.  Main-loop service task and console dispatcher only
/// (filesystem I/O).
///
/// When the file cannot be written (2026-12-09, layered store): the rows
/// stay in memory in chain order and are written first by the next flush,
/// so a short outage loses nothing.  While the outage lasts each new row is
/// also printed on the console (the last resort), one warning marks the
/// start and one the end, and once `PENDING_CAP` is reached the queue is no
/// longer drained — it overflows, and the overflow is reported by a
/// `rows-lost` row when the store is back.
pub fn flush(max: usize) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    // Holding FILE for the whole drain also keeps a nested flush out.
    let _ = FILE.try_with(|file| {
        let fresh_from = file.pending.len();
        if file.pending.len() < PENDING_CAP {
            let lost =
                DROPPED.load(Ordering::Relaxed) + CONTENDED.load(Ordering::Relaxed);
            if let Some(new) = file.loss.take_new(lost) {
                format_row(file, &loss_record(new));
            }
            for _ in 0..max.min(QUEUE_CAP) {
                let Some(Some(rec)) = QUEUE.try_with(|q| {
                    if q.len == 0 {
                        return None;
                    }
                    let rec = q.buf[q.head];
                    q.head = (q.head + 1) % QUEUE_CAP;
                    q.len -= 1;
                    Some(rec)
                }) else {
                    break;
                };
                format_row(file, &rec);
            }
        }
        let written = unix_now();
        text_flush(written);
        if file.pending.is_empty() {
            return;
        }
        // Raw copies first: they must not depend on the file's fate.
        let mut raw_ok = false;
        if file.pending.len() > fresh_from {
            for region in [Region::Backup, Region::Collector] {
                raw_ok |= regions::append(region, &file.pending.as_bytes()[fresh_from..], written);
            }
        }
        if FILE_BYTES.load(Ordering::Relaxed) + file.pending.len() > ROTATE_BYTES {
            rotate(file.disk_prev);
        }
        let ok = write_file(file);
        let notice = file.health.on_write(ok);
        // Nothing took the new rows: flag it, keep serving (owner decision
        // 2026-12-09).  A batch with no new rows tells nothing either way.
        if file.pending.len() > fresh_from || ok {
            let flag = STORE_FLAG.try_with(|f| {
                f.update(ok || raw_ok, crate::kernel::wallclock::monotonic_ms())
            });
            let mut uart = crate::drivers::uart::Uart::new();
            match flag.flatten() {
                Some(it::FlagEvent::Raised) => uart.write_line(
                    "interaction log: FLAGGED: no store takes rows; requests are still served, rows wait in the temporary log (memory) and are printed here",
                ),
                Some(it::FlagEvent::Cleared { held_ms }) => {
                    uart.write_line("interaction log: a store takes rows again; flag cleared");
                    let mut r = loss_record(0);
                    r.outcome = Outcome::Info;
                    r.note = il::Field::new("store-flag-cleared");
                    r.ms = u32::try_from(held_ms).unwrap_or(u32::MAX);
                    emit(r);
                }
                None => {}
            }
        }
        if !ok {
            APPEND_FAILURES.fetch_add(1, Ordering::Relaxed);
            let mut uart = crate::drivers::uart::Uart::new();
            if notice == Some(il::StoreNotice::Failed) {
                let mut line = String::from("interaction log: cannot write the log file");
                if let Some((name, fault)) = last_write_error() {
                    let _ = write!(line, " ({name}: {})", fault.label());
                }
                line.push_str("; rows are held in memory, printed here and retried every 2 s");
                uart.write_line(&line);
            }
            // Last resort: the rows formatted by THIS call, once each.
            for line in file.pending[fresh_from..].lines() {
                uart.write_line(line);
            }
            return;
        }
        if notice == Some(il::StoreNotice::Recovered) {
            crate::drivers::uart::Uart::new()
                .write_line("interaction log: log file is writable again; held rows written");
        }
        file.disk_prev = file.prev;
        FILE_BYTES.fetch_add(file.pending.len(), Ordering::Relaxed);
        PERSISTED.fetch_add(file.pending_rows, Ordering::Relaxed);
        file.pending.clear();
        file.pending_rows = 0;
        // Bind each model row to the audit chain only once it is on disk.
        for (resource, outcome, h) in core::mem::take(&mut file.pending_anchors) {
            audit::audit_log(
                u32::MAX,
                audit::AuditAction::Interaction,
                resource,
                match outcome {
                    Outcome::Ok | Outcome::Info => audit::AuditResult::Success,
                    Outcome::Fail => audit::AuditResult::Failure,
                    Outcome::Denied => audit::AuditResult::Denied,
                },
                il::anchor_word(h),
            );
        }
    });
}

/// Feed every line of `path` to `each`, reading 4 KiB at a time from byte
/// `start`.  A partial first line (when `start` is mid-file) is skipped.
fn for_each_line(path: &str, start: usize, mut each: impl FnMut(&str)) -> Result<(), ()> {
    let size = fs::stat_path(path)
        .map(|(_, s)| usize::try_from(s).unwrap_or(usize::MAX))
        .map_err(|_| ())?;
    let mut pending: Vec<u8> = Vec::with_capacity(il::MAX_LINE);
    let mut skip_first = start > 0;
    let mut off = start.min(size);
    let mut chunk = [0u8; 4096];
    while off < size {
        let want = (size - off).min(chunk.len());
        let n = fs::read_file_chunk_path(path, off, &mut chunk[..want]).map_err(|_| ())?;
        if n == 0 {
            break;
        }
        off += n;
        for &b in &chunk[..n] {
            if b != b'\n' {
                if pending.len() < il::MAX_LINE + 64 {
                    pending.push(b);
                }
                continue;
            }
            if skip_first {
                skip_first = false;
            } else if let Ok(line) = core::str::from_utf8(&pending) {
                each(line);
            }
            pending.clear();
        }
    }
    Ok(())
}

/// The last `max_lines` rows that match `filter`, oldest first, looking at
/// the final 128 KiB of the current file.  `Err` = file unreadable.
pub fn tail(
    filter: &il::Filter<'_>,
    max_lines: usize,
    mut out: impl FnMut(&str),
) -> Result<(), ()> {
    flush(QUEUE_CAP);
    let size = fs::stat_path(LOG_PATH)
        .map(|(_, s)| usize::try_from(s).unwrap_or(usize::MAX))
        .map_err(|_| ())?;
    let mut keep: VecDeque<String> = VecDeque::with_capacity(max_lines.min(64));
    for_each_line(LOG_PATH, size.saturating_sub(128 * 1024), |line| {
        if filter.matches(line) {
            if keep.len() == max_lines {
                keep.pop_front();
            }
            keep.push_back(String::from(line));
        }
    })?;
    for line in &keep {
        out(line);
    }
    Ok(())
}

/// Result of checking one file's chain.
pub struct FileVerdict {
    pub lines: u32,
    pub first_fault: Option<(u32, il::LineFault)>,
    /// The last line's hash matches the chain state the kernel holds (only
    /// meaningful for the current file).
    pub head_matches: bool,
}

/// Check the chain of the current file (`rotated` = the `.1` generation).
/// `None` = no such file.
pub fn verify(rotated: bool) -> Option<FileVerdict> {
    flush(QUEUE_CAP);
    let path = if rotated { LOG_PREV_PATH } else { LOG_PATH };
    let mut v = il::Verifier::new(sha);
    for_each_line(path, 0, |line| v.feed(line)).ok()?;
    let held = FILE.try_with(|f| f.disk_prev);
    Some(FileVerdict {
        lines: v.lines,
        first_fault: v.first_fault,
        head_matches: rotated || v.lines == 0 || (v.head().is_some() && v.head() == held),
    })
}

/// Check the chain of the rows in a raw region.  `None` = no region.  A
/// ring that has wrapped or been purged starts mid-chain (its first row's
/// `prev=` is the anchor), and a torn sector shows as a missing-row fault
/// after it.  Sealed text lines are not rows and are skipped.
pub fn verify_region(region: Region) -> Option<FileVerdict> {
    flush(QUEUE_CAP);
    let mut v = il::Verifier::for_region(sha);
    if !regions::for_each_line(region, |line| {
        if !it::is_text_line(line) {
            v.feed(line);
        }
    }) {
        return None;
    }
    let held = FILE.try_with(|f| f.prev);
    REGION_BREAKS.store(v.breaks, Ordering::Relaxed);
    Some(FileVerdict {
        lines: v.lines,
        first_fault: v.first_fault,
        head_matches: v.lines == 0 || (v.head().is_some() && v.head() == held),
    })
}

/// Chain restarts the last `verify_region` passed (collector failovers).
static REGION_BREAKS: AtomicU32 = AtomicU32::new(0);

pub fn last_region_breaks() -> u32 {
    REGION_BREAKS.load(Ordering::Relaxed)
}

pub fn file_bytes() -> usize {
    FILE_BYTES.load(Ordering::Relaxed)
}
