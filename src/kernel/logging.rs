use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::drivers::uart;
use crate::kernel::fs;

/// Guard against re-entrant logging (fs error → `log_system` → append → fs error → …).
static IN_LOG: AtomicBool = AtomicBool::new(false);
static REENTRANT_DROP_COUNT: AtomicU64 = AtomicU64::new(0);

const LOG_DIR: &str = "/var/log";
const AUDIT_LOG_PATH: &str = "/var/log/audit.log";
const AUDIT_LOG_PREV_PATH: &str = "/var/log/audit.log.1";
const AUDIT_LOG_ROTATE_BYTES: usize = 14 * 1024;
const MAX_FIELD_LEN: usize = 64;
const REMOTE_QUEUE_CAP: usize = 64;
const LOCAL_QUEUE_CAP: usize = 64;
const RECENT_QUEUE_CAP: usize = 64;
const RECENT_FIELD_LEN: usize = 32;
const MAX_LINE_LEN: usize = 256;
const LOG_MAC_KEY: u64 = 0x7A0C_B4D1_58E2_912F;

#[derive(Copy, Clone)]
pub enum LogCategory {
    System,
    Auth,
    Network,
    Security,
    Audit,
}

#[derive(Copy, Clone)]
pub enum LogOutcome {
    Info,
    Success,
    Failure,
    Denied,
}

pub struct LogEvent<'a> {
    pub tick: u64,
    pub category: LogCategory,
    pub actor: &'a str,
    pub action: &'a str,
    pub target: &'a str,
    pub outcome: LogOutcome,
    pub reason: &'a str,
}

#[derive(Copy, Clone)]
pub struct RemoteEnvelope {
    pub seq: u64,
    pub tick: u64,
    pub category: u8,
    pub outcome: u8,
    pub mac: u64,
}

impl RemoteEnvelope {
    const fn empty() -> Self {
        Self {
            seq: 0,
            tick: 0,
            category: 0,
            outcome: 0,
            mac: 0,
        }
    }
}

#[derive(Copy, Clone)]
pub struct RecentEvent {
    pub tick: u64,
    pub category: LogCategory,
    pub outcome: LogOutcome,
    actor_len: u8,
    action_len: u8,
    reason_len: u8,
    actor: [u8; RECENT_FIELD_LEN],
    action: [u8; RECENT_FIELD_LEN],
    reason: [u8; RECENT_FIELD_LEN],
}

impl RecentEvent {
    pub const fn empty() -> Self {
        Self {
            tick: 0,
            category: LogCategory::System,
            outcome: LogOutcome::Info,
            actor_len: 0,
            action_len: 0,
            reason_len: 0,
            actor: [0; RECENT_FIELD_LEN],
            action: [0; RECENT_FIELD_LEN],
            reason: [0; RECENT_FIELD_LEN],
        }
    }

    fn from_parts(
        tick: u64,
        category: LogCategory,
        outcome: LogOutcome,
        actor: &str,
        action: &str,
        reason: &str,
    ) -> Self {
        let (actor_buf, actor_len) = copy_recent_field(actor);
        let (action_buf, action_len) = copy_recent_field(action);
        let (reason_buf, reason_len) = copy_recent_field(reason);
        Self {
            tick,
            category,
            outcome,
            actor_len,
            action_len,
            reason_len,
            actor: actor_buf,
            action: action_buf,
            reason: reason_buf,
        }
    }

    pub fn actor_bytes(&self) -> &[u8] {
        &self.actor[..self.actor_len as usize]
    }

    pub fn action_bytes(&self) -> &[u8] {
        &self.action[..self.action_len as usize]
    }

    pub fn reason_bytes(&self) -> &[u8] {
        &self.reason[..self.reason_len as usize]
    }
}

struct LoggerState {
    seq: u64,
    prev_mac: u64,
    dropped_local: u64,
    dropped_remote: u64,
    remote: [RemoteEnvelope; REMOTE_QUEUE_CAP],
    remote_head: usize,
    remote_len: usize,
    recent: [RecentEvent; RECENT_QUEUE_CAP],
    recent_head: usize,
    recent_len: usize,
    // Deferred local write queue — log_event enqueues, flush_pending writes to FS
    local_queue: Vec<String>,
    local_head: usize,
    local_len: usize,
}

impl LoggerState {
    const fn new() -> Self {
        Self {
            seq: 0,
            prev_mac: 0,
            dropped_local: 0,
            dropped_remote: 0,
            remote: [RemoteEnvelope::empty(); REMOTE_QUEUE_CAP],
            remote_head: 0,
            remote_len: 0,
            recent: [RecentEvent::empty(); RECENT_QUEUE_CAP],
            recent_head: 0,
            recent_len: 0,
            local_queue: Vec::new(),
            local_head: 0,
            local_len: 0,
        }
    }
}

struct GlobalLogger {
    inner: UnsafeCell<LoggerState>,
}

unsafe impl Sync for GlobalLogger {}

impl GlobalLogger {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(LoggerState::new()),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut LoggerState) -> R) -> R {
        let logger = unsafe { &mut *self.inner.get() };
        f(logger)
    }
}

static LOGGER: GlobalLogger = GlobalLogger::new();
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static EARLY_BOOT_NOALLOC: AtomicBool = AtomicBool::new(true);

pub fn init() {
    let _ = fs::create_dir_path("/var");
    let _ = fs::create_dir_path(LOG_DIR);
    rotate_if_needed();
    ensure_target();
    INITIALIZED.store(true, Ordering::Release);

    // Emit a bootstrap audit entry so log chains begin with an explicit marker.
    log_system(
        0,
        "logging-service-init",
        LogOutcome::Success,
        "logger-online",
    );
}

pub fn finish_boot_phase() {
    EARLY_BOOT_NOALLOC.store(false, Ordering::Release);
}

pub fn log_system(tick: u64, action: &str, outcome: LogOutcome, reason: &str) {
    log_event(LogEvent {
        tick,
        category: LogCategory::System,
        actor: "kernel",
        action,
        target: "system",
        outcome,
        reason,
    });
}

pub fn log_auth(
    tick: u64,
    actor: &str,
    action: &str,
    target: &str,
    outcome: LogOutcome,
    reason: &str,
) {
    log_event(LogEvent {
        tick,
        category: LogCategory::Auth,
        actor,
        action,
        target,
        outcome,
        reason,
    });
}

pub fn log_network(
    tick: u64,
    actor: &str,
    action: &str,
    target: &str,
    outcome: LogOutcome,
    reason: &str,
) {
    log_event(LogEvent {
        tick,
        category: LogCategory::Network,
        actor,
        action,
        target,
        outcome,
        reason,
    });
}

/// Log cam frame decode/blit stats (deferred from camstream hot path).
pub fn log_cam_stats(tick: u64, frame_num: u32, decode_us: u32, blit_us: u32, jpeg_sz: u32) {
    use alloc::format;
    let detail = format!("f={frame_num} dec={decode_us}us blit={blit_us}us sz={jpeg_sz}");
    log_event(LogEvent {
        tick,
        category: LogCategory::Network,
        actor: "camstream",
        action: "frame-stats",
        target: "jpeg",
        outcome: LogOutcome::Info,
        reason: &detail,
    });
}

pub fn log_security(
    tick: u64,
    actor: &str,
    action: &str,
    target: &str,
    outcome: LogOutcome,
    reason: &str,
) {
    log_event(LogEvent {
        tick,
        category: LogCategory::Security,
        actor,
        action,
        target,
        outcome,
        reason,
    });
}

/// Events dropped by the re-entrancy guard in `log_event` (svc status).
pub fn reentrant_drops() -> u64 {
    REENTRANT_DROP_COUNT.load(Ordering::Relaxed)
}

// 2026-10-29 (IEC 62304 §5.5.2): `LogEvent` is a borrowed-view struct passed
// by value deliberately: this is the hot, central logging entry point and the
// event view is cheaper to move than to reborrow at every call site.
#[allow(clippy::needless_pass_by_value)]
pub fn log_event(event: LogEvent<'_>) {
    // Prevent re-entrant logging (e.g. fs error → log → fs → log → stack overflow).
    if IN_LOG.swap(true, Ordering::Acquire) {
        // Already inside a log call — drop this event and avoid UART spam.
        REENTRANT_DROP_COUNT.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // During early boot, keep structured logging allocation-free so service
    // initialization cannot wedge on heap-heavy audit formatting.
    if EARLY_BOOT_NOALLOC.load(Ordering::Acquire) {
        let actor = redact_if_sensitive(event.actor);
        let action = redact_if_sensitive(event.action);
        let reason = redact_if_sensitive(event.reason);
        LOGGER.with_mut(|state| {
            state.seq = state.seq.wrapping_add(1);
            enqueue_recent(
                state,
                RecentEvent::from_parts(
                    event.tick,
                    event.category,
                    event.outcome,
                    actor,
                    action,
                    reason,
                ),
            );
        });
        IN_LOG.store(false, Ordering::Release);
        return;
    }

    let actor = sanitize_field(event.actor);
    let action = sanitize_field(event.action);
    let target = sanitize_field(event.target);
    let reason = sanitize_field(event.reason);
    let category = category_label(event.category);
    let outcome = outcome_label(event.outcome);
    let category_code = category_code(event.category);
    let outcome_code = outcome_code(event.outcome);

    // Calendar time + quality on every persisted line (UCF TIME-001); "unset"
    // is explicit rather than a fabricated date.  `tick` stays as the
    // caller-supplied correlation value (platform-boot-time-power-02).
    let wall = crate::kernel::wallclock::anchor().map(|a| {
        (
            a.unix_ms_at(crate::kernel::wallclock::monotonic_ms()) / 1_000,
            a.quality,
        )
    });
    let utc_buf = wall.map(|(s, _)| crate::kernel::time_civil::iso8601_utc(s));
    let utc = utc_buf
        .as_ref()
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("unset");
    let tq = wall.map_or("unset", |(_, q)| q.as_str());
    let (seq, prev_mac, mac) = LOGGER.with_mut(|state| {
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        let prev_mac = state.prev_mac;
        let payload = format!(
            "utc={} tq={} tick={} seq={} cat={} actor={} action={} target={} outcome={} reason={} prev={:016x}",
            utc, tq, event.tick, seq, category, actor, action, target, outcome, reason, prev_mac
        );
        let mac = fnv1a64(payload.as_bytes(), LOG_MAC_KEY ^ prev_mac ^ seq);
        state.prev_mac = mac;
        enqueue_remote(
            state,
            RemoteEnvelope {
                seq,
                tick: event.tick,
                category: category_code,
                outcome: outcome_code,
                mac,
            },
        );
        enqueue_recent(
            state,
            RecentEvent::from_parts(
                event.tick,
                event.category,
                event.outcome,
                &actor,
                &action,
                &reason,
            ),
        );
        (seq, prev_mac, mac)
    });

    let line = format!(
        "audit tick={} seq={} cat={} actor={} action={} target={} outcome={} reason={} prev={:016x} mac={:016x}",
        event.tick, seq, category_label(event.category), actor, action, target, outcome_label(event.outcome), reason, prev_mac, mac
    );

    // Enqueue for deferred FS write — no filesystem I/O on the caller's path.
    LOGGER.with_mut(|state| {
        enqueue_local(state, line);
    });

    IN_LOG.store(false, Ordering::Release);
}

pub fn snapshot_drop_counters() -> (u64, u64) {
    LOGGER.with_mut(|state| (state.dropped_local, state.dropped_remote))
}

/// Lines currently waiting in the deferred local queue (observability for
/// `log stats`; the 2026-10-23 drain fix made a shallow queue meaningful).
pub fn local_queued() -> usize {
    LOGGER.with_mut(|state| state.local_len)
}

/// Drain the local event queue now when it is half full (2026-11-04).  The
/// service loop only drains while the console is idle, so a burst of events
/// overwrote the oldest queued ones (`drops local=`) and left holes in the
/// MAC-chained /var/log/audit.log.  Task context only — the service loop and
/// the console dispatcher call it.
pub fn flush_if_pressured() {
    if local_queued() >= LOCAL_QUEUE_CAP / 2 {
        flush_pending_limited(LOCAL_QUEUE_CAP);
    }
}

/// Total events accepted by `log_event` this boot (the `seq` counter).
pub fn event_seq() -> u64 {
    LOGGER.with_mut(|state| state.seq)
}

/// Early-boot no-alloc flag state (diagnostic for `log stats`, 2026-10-23).
pub fn early_boot_active() -> bool {
    EARLY_BOOT_NOALLOC.load(Ordering::Acquire)
}

pub fn drain_remote(out: &mut [RemoteEnvelope]) -> usize {
    LOGGER.with_mut(|state| {
        if out.is_empty() || state.remote_len == 0 {
            return 0;
        }

        let mut written = 0usize;
        while written < out.len() && state.remote_len > 0 {
            // Oldest entry is at remote_head (see the 2026-10-23 note in
            // flush_pending_budgeted).
            out[written] = state.remote[state.remote_head];
            state.remote_head = (state.remote_head + 1) % REMOTE_QUEUE_CAP;
            state.remote_len -= 1;
            written += 1;
        }
        written
    })
}

pub fn drain_recent(out: &mut [RecentEvent]) -> usize {
    LOGGER.with_mut(|state| {
        if out.is_empty() || state.recent_len == 0 {
            return 0;
        }

        let mut written = 0usize;
        while written < out.len() && state.recent_len > 0 {
            // Oldest entry is at recent_head (see the 2026-10-23 note in
            // flush_pending_budgeted).
            out[written] = state.recent[state.recent_head];
            state.recent_head = (state.recent_head + 1) % RECENT_QUEUE_CAP;
            state.recent_len -= 1;
            written += 1;
        }
        written
    })
}

fn ensure_target() {
    if fs::resolve_path(AUDIT_LOG_PATH).ok().flatten().is_none() {
        let _ = fs::create_file_path(AUDIT_LOG_PATH, b"");
    }
}

/// Approximate byte counter for the current audit log file.
/// Avoids an expensive `fs::read_file_path` probe on every `append_line` call.
/// Uses an atomic to prevent data races when called from multiple contexts.
static AUDIT_LOG_BYTES: AtomicUsize = AtomicUsize::new(0);
/// Persist failures in `append_line` — surfaced via `log stats` so a broken
/// FS path is visible instead of silently empty (2026-10-23 LOG-001 debug).
static APPEND_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Number of failed audit.log append attempts this boot.
pub fn append_failures() -> u64 {
    APPEND_FAILURES.load(Ordering::Relaxed)
}

fn rotate_if_needed() {
    let approx = AUDIT_LOG_BYTES.load(Ordering::Relaxed);
    if approx < AUDIT_LOG_ROTATE_BYTES {
        return; // fast path: file is definitely under the limit
    }
    // Byte counter says we might be over — do the actual FS probe to confirm
    let mut probe = [0u8; AUDIT_LOG_ROTATE_BYTES];
    let should_rotate = match fs::read_file_path(AUDIT_LOG_PATH, &mut probe) {
        Ok(len) => len >= AUDIT_LOG_ROTATE_BYTES,
        Err(fs::FsError::BufferTooSmall) => true,
        Err(_) => false,
    };

    if should_rotate {
        let _ = fs::delete_path(AUDIT_LOG_PREV_PATH);
        let _ = fs::rename_path(AUDIT_LOG_PATH, AUDIT_LOG_PREV_PATH);
        let _ = fs::create_file_path(AUDIT_LOG_PATH, b"");
        AUDIT_LOG_BYTES.store(0, Ordering::Relaxed);
    }
}

fn append_line(line: &str) -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        let mut u = uart::Uart::new();
        u.write_line(line);
        return true;
    }

    rotate_if_needed();
    ensure_target();

    // One EFS2 append per line (2026-11-03 typing-lag fix): the text and its
    // '\n' used to be two appends = two synchronous commits to the boot SD
    // on the main loop. A single append also cannot leave a line without
    // its terminator if the second commit failed.
    let mut record = Vec::with_capacity(line.len() + 1);
    record.extend_from_slice(line.as_bytes());
    record.push(b'\n');
    if fs::append_file_path(AUDIT_LOG_PATH, &record).is_err() {
        APPEND_FAILURES.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    AUDIT_LOG_BYTES.fetch_add(line.len() + 1, Ordering::Relaxed);
    true
}

fn enqueue_local(state: &mut LoggerState, line: String) {
    // Lazily grow the backing vec to ring-buffer capacity
    while state.local_queue.len() < LOCAL_QUEUE_CAP {
        state.local_queue.push(String::new());
    }
    if state.local_len == LOCAL_QUEUE_CAP {
        // Ring full — overwrite oldest
        state.local_head = (state.local_head + 1) % LOCAL_QUEUE_CAP;
        state.dropped_local = state.dropped_local.wrapping_add(1);
    } else {
        state.local_len += 1;
    }
    let idx = (state.local_head + state.local_len - 1) % LOCAL_QUEUE_CAP;
    state.local_queue[idx] = line;
}

/// Drain queued audit lines to the filesystem.
/// Called from a lower-frequency service task so log writes do not run in the
/// same hot path as console input polling.
const DEFAULT_FLUSH_PER_POLL: usize = 8;

fn flush_pending_budgeted(max_flush: usize) {
    if max_flush == 0 {
        return;
    }

    // Guard: if we're already inside a log_event call, skip to avoid
    // re-entrant FS → log → FS loops.
    if IN_LOG.swap(true, Ordering::Acquire) {
        return;
    }
    for _ in 0..max_flush {
        let line = LOGGER.with_mut(|state| {
            if state.local_len == 0 {
                return None;
            }
            // 2026-10-23 LOG-001 fix: the oldest queued line is at
            // `local_head`, NOT at (head + CAP - len) — that formula only
            // coincides with head once the ring has wrapped, so a queue that
            // never filled (fewer than 64 events all boot) drained empty
            // slots and audit.log silently stayed empty.  Same bug class
            // fixed in drain_remote/drain_recent below.
            let tail = state.local_head;
            let l = core::mem::take(&mut state.local_queue[tail]);
            state.local_head = (state.local_head + 1) % LOCAL_QUEUE_CAP;
            state.local_len -= 1;
            Some(l)
        });
        match line {
            Some(l) if !l.is_empty() => {
                append_line(&l);
            }
            Some(_) => {}
            None => break,
        }
    }
    IN_LOG.store(false, Ordering::Release);
}

pub fn flush_pending() {
    flush_pending_budgeted(DEFAULT_FLUSH_PER_POLL);
}

pub fn flush_pending_limited(max_flush: usize) {
    flush_pending_budgeted(max_flush.max(1));
}

fn enqueue_remote(state: &mut LoggerState, entry: RemoteEnvelope) {
    if state.remote_len == REMOTE_QUEUE_CAP {
        state.remote_head = (state.remote_head + 1) % REMOTE_QUEUE_CAP;
        state.dropped_remote = state.dropped_remote.wrapping_add(1);
    } else {
        state.remote_len += 1;
    }

    let idx = (state.remote_head + state.remote_len - 1) % REMOTE_QUEUE_CAP;
    state.remote[idx] = entry;
}

fn enqueue_recent(state: &mut LoggerState, entry: RecentEvent) {
    if state.recent_len == RECENT_QUEUE_CAP {
        state.recent_head = (state.recent_head + 1) % RECENT_QUEUE_CAP;
    } else {
        state.recent_len += 1;
    }

    let idx = (state.recent_head + state.recent_len - 1) % RECENT_QUEUE_CAP;
    state.recent[idx] = entry;
}

fn sanitize_field(raw: &str) -> String {
    if contains_sensitive(raw.as_bytes()) {
        return String::from("REDACTED");
    }

    // 2026-10-27: filter per CHAR, not per byte. The old loop walked
    // `raw.as_bytes()` and replaced every byte outside [A-Za-z0-9-_.:/] with
    // '_', so a single CJK char (3 UTF-8 bytes) became three underscores —
    // all non-ASCII text in persisted audit fields was destroyed. Now the
    // ASCII allowed-set behavior is byte-for-byte identical (existing log
    // parsers key off it), and any NON-ASCII char is kept unless it is a
    // control char (`char::is_control` — C1 controls, format chars that
    // would scramble log tooling). Rejected chars become ONE '_' per char,
    // not per byte. Input is &str so it is valid UTF-8 by construction; the
    // 64-byte field cap now breaks at a char boundary instead of splitting
    // a multi-byte sequence (a change only for inputs the old code mangled
    // anyway).
    let mut out = String::new();
    for ch in raw.chars() {
        let keep = if ch.is_ascii() {
            ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/')
        } else {
            !ch.is_control()
        };
        let emit = if keep { ch } else { '_' };
        if out.len() + emit.len_utf8() > MAX_FIELD_LEN {
            break;
        }
        out.push(emit);
    }

    if out.is_empty() {
        out.push('-');
    }
    out
}

fn copy_recent_field(raw: &str) -> ([u8; RECENT_FIELD_LEN], u8) {
    let mut out = [0u8; RECENT_FIELD_LEN];
    let len = raw.len().min(RECENT_FIELD_LEN);
    out[..len].copy_from_slice(&raw.as_bytes()[..len]);
    (out, len as u8)
}

fn redact_if_sensitive(raw: &str) -> &str {
    if contains_sensitive(raw.as_bytes()) {
        "REDACTED"
    } else {
        raw
    }
}

// Single implementation lives in the pure leaf `console_line.rs` (shared
// with the console tee, console_log.rs) so redaction semantics cannot drift
// between the structured event log and the persisted console transcript.
fn contains_sensitive(bytes: &[u8]) -> bool {
    crate::kernel::console_line::contains_sensitive(bytes)
}

fn category_label(category: LogCategory) -> &'static str {
    match category {
        LogCategory::System => "system",
        LogCategory::Auth => "auth",
        LogCategory::Network => "network",
        LogCategory::Security => "security",
        LogCategory::Audit => "audit",
    }
}

fn category_code(category: LogCategory) -> u8 {
    match category {
        LogCategory::System => 1,
        LogCategory::Auth => 2,
        LogCategory::Network => 3,
        LogCategory::Security => 4,
        LogCategory::Audit => 5,
    }
}

fn outcome_label(outcome: LogOutcome) -> &'static str {
    match outcome {
        LogOutcome::Info => "info",
        LogOutcome::Success => "success",
        LogOutcome::Failure => "failure",
        LogOutcome::Denied => "denied",
    }
}

fn outcome_code(outcome: LogOutcome) -> u8 {
    match outcome {
        LogOutcome::Info => 1,
        LogOutcome::Success => 2,
        LogOutcome::Failure => 3,
        LogOutcome::Denied => 4,
    }
}

fn fnv1a64(data: &[u8], seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for &b in data {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}
