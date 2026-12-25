//! Console tee → persistent `/var/log/console.log` (EFS2).
//!
//! Compliance: closes the LOG-001 coverage gap flagged in
//! `docs/compliance/UCF_CONTROLS.yaml` ("console-originated privileged verbs
//! are largely unaudited") by persisting everything the local console prints,
//! not just the ~390 structured `logging::log_*` events. SOC 2 CC7.2/CC7.3,
//! ISO 27001 A.8.15/A.8.16, HIPAA §164.312(b), IEC 81001-5-1 5.4.6.
//!
//! Design notes:
//! - Hooked from `Uart::write_line`/`Uart::write` only — never `write_byte`,
//!   which is the keystroke-echo path; typed input (including password
//!   entry) must not reach persistent storage.
//! - Deferred-write architecture mirrors `logging.rs`: `tee()` only enqueues
//!   into an in-RAM ring; `flush_pending_limited()` runs from the idle-gated
//!   service task so disk I/O never sits on the console hot path.
//! - Allocation-free until `finish_boot_phase()` (same discipline as
//!   `logging::EARLY_BOOT_NOALLOC`, which exists because heap-heavy work
//!   during service bring-up can wedge boot); early lines go to a static
//!   4 KiB ring and are drained into the heap queue afterwards.
//! - Lines bearing credential tokens are replaced by a redaction marker via
//!   the shared scan in `console_line.rs`.
//! - Rotation: 64 KiB → `console.log.1` (one previous generation), separate
//!   from `audit.log` so chatty console output cannot evict structured
//!   security events.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::kernel::console_line::{
    contains_sensitive, status_note_to_console, LineAssembler, TEE_LINE_CAP,
};
use crate::kernel::{fs, private_line};

const LOG_DIR: &str = "/var/log";
const CONSOLE_LOG_PATH: &str = "/var/log/console.log";
const CONSOLE_LOG_PREV_PATH: &str = "/var/log/console.log.1";
const CONSOLE_LOG_ROTATE_BYTES: usize = 64 * 1024;
const QUEUE_CAP: usize = 64;
const EARLY_RING_CAP: usize = 4096;
const REDACTED_LINE: &str = "[console line withheld: credential token]";
/// A person chose the name, it can be a patient's (2026-12-24).
const RECORD_LINE: &str = "[console line withheld: name of a record file]";

/// Set by `init()` (after `logging::init`, once EFS2 is mounted): flush may
/// touch the filesystem.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Set by `finish_boot_phase()`: the tee may allocate (heap queue) and the
/// early-boot ring drains into it.
static HEAP_OK: AtomicBool = AtomicBool::new(false);
/// Re-entrancy guard (tee ← uart ← logging-fallback-write ← flush …).
static IN_TEE: AtomicBool = AtomicBool::new(false);
static TEE_DROPPED: AtomicU64 = AtomicU64::new(0);
static CONSOLE_LOG_BYTES: AtomicUsize = AtomicUsize::new(0);

// ── Console-notices gate (2026-10-27) ─────────────────────────────────────
// Chatty boot/background status lines (`nexusai:`/`console:`/`sshd:` init,
// DHCP/ARP progress, SMP online, USB HID probes, LLM plan-prefix warm)
// interleaved with the interactive prompt and broke line editing on the
// console. They now route through `status_note`: UART (auto-teed) only when
// notices are enabled, log-only via `tee_line` otherwise, so this transcript
// keeps the full stream either way. Default is QUIET; the QEMU expect
// scenarios that grep these lines from the serial transcript build with
// NEXUSAI_CONSOLE_NOTICES=1 (build.rs maps it to the compile-time default
// below) because boot-phase lines print before any runtime
// `console notices on` could take effect.
static NOTICES_ENABLED: AtomicBool = AtomicBool::new(DEFAULT_NOTICES);
// build.rs emits the _DEFAULT var only when NEXUSAI_CONSOLE_NOTICES=1, so a
// const `is_some()` is the whole check (matches! on a `str` is not const).
const DEFAULT_NOTICES: bool = option_env!("NEXUSAI_CONSOLE_NOTICES_DEFAULT").is_some();

struct TeeState {
    assembler: LineAssembler,
    queue: Vec<String>,
    q_head: usize,
    q_len: usize,
    /// Pre-heap ring of complete lines, `\n`-separated; oldest bytes are
    /// overwritten on overflow (most-recent boot lines survive).
    early: [u8; EARLY_RING_CAP],
    early_head: usize,
    early_len: usize,
}

impl TeeState {
    const fn new() -> Self {
        Self {
            assembler: LineAssembler::new(),
            queue: Vec::new(),
            q_head: 0,
            q_len: 0,
            early: [0; EARLY_RING_CAP],
            early_head: 0,
            early_len: 0,
        }
    }
}

struct TeeGlobal {
    inner: UnsafeCell<TeeState>,
}

// Safety: every access to the inner state goes through `with_mut`, and the
// public entry points serialize `with_mut` with the IN_TEE re-entry guard.
unsafe impl Sync for TeeGlobal {}

impl TeeGlobal {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(TeeState::new()),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut TeeState) -> R) -> R {
        // Safety: cooperative kernel; concurrent access is additionally
        // serialised by the IN_TEE guard at every public entry point.
        let state = unsafe { &mut *self.inner.get() };
        f(state)
    }
}

static TEE: TeeGlobal = TeeGlobal::new();

/// Mirror console output into the persistent log queue. Called from
/// `Uart::write_line`/`Uart::write` after the bytes hit the wire.
pub fn tee(bytes: &[u8]) {
    // What a line about a patient prints may repeat it (2026-12-24).
    if private_line::withhold(bytes) {
        if private_line::long() {
            tee_line(&alloc::format!(
                "{}, it goes on",
                private_line::WITHHELD_NOTE
            ));
        }
        return;
    }
    if IN_TEE.swap(true, Ordering::Acquire) {
        TEE_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    TEE.with_mut(|state| {
        for &b in bytes {
            if let Some(len) = state.assembler.feed(b) {
                // Copy the completed line out of the assembler before
                // touching the rest of the state (borrow split).
                let mut tmp = [0u8; TEE_LINE_CAP];
                tmp[..len].copy_from_slice(&state.assembler.line()[..len]);
                handle_line(state, &tmp[..len]);
            }
        }
    });
    IN_TEE.store(false, Ordering::Release);
}

/// What stands in the log in place of a line it must not have.
fn logged(line: &[u8]) -> Option<&'static str> {
    use crate::kernel::console_predicates::{shows_a_record_file, EXPORTED, EXPORTED_TO};

    if contains_sensitive(line) {
        Some(REDACTED_LINE)
    } else if shows_a_record_file(line) {
        Some(RECORD_LINE)
    } else if line == EXPORTED_TO.as_bytes() {
        Some(EXPORTED)
    } else {
        None
    }
}

fn handle_line(state: &mut TeeState, line: &[u8]) {
    if line.is_empty() {
        return;
    }
    if HEAP_OK.load(Ordering::Acquire) {
        let owned = if let Some(instead) = logged(line) {
            String::from(instead)
        } else {
            // 2026-10-27: decode the line as UTF-8. The previous
            // `s.push(b as char)` Latin-1 widening mapped every byte to a
            // char, so a multi-byte UTF-8 char was re-encoded as one
            // 2-byte sequence PER BYTE — the persisted log double-encoded
            // (e.g. `—` (E2 80 94) surfaced as `â`). With lossy decode,
            // valid UTF-8 lines persist byte-identical and invalid bytes
            // become U+FFFD instead of mojibake. The redaction scan above
            // runs on the raw bytes (its tokens are pure ASCII), so the
            // decode order does not weaken it.
            String::from_utf8_lossy(line).into_owned()
        };
        // `rec console` session copy (2026-11-30): after redaction, so it
        // never holds more than console.log does.  One atomic load when off.
        crate::kernel::screen_capture::console_line(&owned);
        enqueue_heap(state, owned);
    } else {
        enqueue_early(state, line);
    }
}

fn enqueue_heap(state: &mut TeeState, line: String) {
    while state.queue.len() < QUEUE_CAP {
        state.queue.push(String::new());
    }
    if state.q_len == QUEUE_CAP {
        state.q_head = (state.q_head + 1) % QUEUE_CAP;
        TEE_DROPPED.fetch_add(1, Ordering::Relaxed);
    } else {
        state.q_len += 1;
    }
    let idx = (state.q_head + state.q_len - 1) % QUEUE_CAP;
    state.queue[idx] = line;
}

fn enqueue_early(state: &mut TeeState, line: &[u8]) {
    let need = line.len() + 1; // trailing '\n' separator
    if need > EARLY_RING_CAP {
        TEE_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    while EARLY_RING_CAP - state.early_len < need {
        // Drop the oldest line: advance head past its terminating '\n'.
        let mut n = 0usize;
        while n < state.early_len {
            let b = state.early[(state.early_head + n) % EARLY_RING_CAP];
            n += 1;
            if b == b'\n' {
                break;
            }
        }
        state.early_head = (state.early_head + n) % EARLY_RING_CAP;
        state.early_len -= n;
        TEE_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    let tail = (state.early_head + state.early_len) % EARLY_RING_CAP;
    for (i, &b) in line.iter().enumerate() {
        state.early[(tail + i) % EARLY_RING_CAP] = b;
    }
    state.early[(tail + line.len()) % EARLY_RING_CAP] = b'\n';
    state.early_len += need;
}

/// Initialise the persistent target. Called from `kmain` right after
/// `logging::init()` (EFS2 is mounted by then).
pub fn init() {
    let _ = fs::create_dir_path("/var");
    let _ = fs::create_dir_path(LOG_DIR);
    rotate_if_needed();
    ensure_target();
    ARMED.store(true, Ordering::Release);
}

/// End of the allocation-free boot window: move any early-ring lines into
/// the heap queue so they reach disk with the rest of the backlog.
pub fn finish_boot_phase() {
    if IN_TEE.swap(true, Ordering::Acquire) {
        return;
    }
    HEAP_OK.store(true, Ordering::Release);
    TEE.with_mut(|state| {
        let mut line_start = 0usize;
        for i in 0..state.early_len {
            if state.early[(state.early_head + i) % EARLY_RING_CAP] == b'\n' {
                let line_len = i - line_start;
                // Copy the ring bytes out first — the ring wraps, so there is
                // no contiguous slice to decode, and `enqueue_heap` needs the
                // &mut borrow back afterwards. Heap use is legal here: this
                // fn IS the end of the no-alloc window (HEAP_OK set above).
                let mut bytes = Vec::with_capacity(line_len);
                for j in 0..line_len {
                    bytes.push(state.early[(state.early_head + line_start + j) % EARLY_RING_CAP]);
                }
                // 2026-10-27: same UTF-8 fix as `handle_line` — the early ring
                // used to be promoted with per-byte `b as char` Latin-1
                // widening, double-encoding every non-ASCII boot line.
                let mut s = String::from_utf8_lossy(&bytes).into_owned();
                if !s.is_empty() {
                    if let Some(instead) = logged(s.as_bytes()) {
                        s = String::from(instead);
                    }
                    enqueue_heap(state, s);
                }
                line_start = i + 1;
            }
        }
        state.early_head = 0;
        state.early_len = 0;
    });
    IN_TEE.store(false, Ordering::Release);
}

/// Drain queued console lines to EFS2. Called from the same idle-gated
/// service-task slot as `logging::flush_pending_limited`.
pub fn flush_pending_limited(max_flush: usize) {
    if max_flush == 0 || !ARMED.load(Ordering::Acquire) {
        return;
    }
    if IN_TEE.swap(true, Ordering::Acquire) {
        return;
    }
    for _ in 0..max_flush {
        let line = TEE.with_mut(|state| {
            if state.q_len == 0 {
                return None;
            }
            // Oldest line is at q_head — do NOT use the (head + CAP - len)
            // form; that only works once the ring has wrapped (see the
            // 2026-10-23 LOG-001 fix note in logging.rs).
            let tail = state.q_head;
            let l = core::mem::take(&mut state.queue[tail]);
            state.q_head = (state.q_head + 1) % QUEUE_CAP;
            state.q_len -= 1;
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
    IN_TEE.store(false, Ordering::Release);
}

/// Lines dropped by ring overflow / re-entrancy (surfaced via `log stats`).
pub fn dropped_count() -> u64 {
    TEE_DROPPED.load(Ordering::Relaxed)
}

/// Runtime gate for console status notes (`console notices [on|off]`).
/// In-memory only — same persistence model as `console heartbeat`.
pub fn notices_enabled() -> bool {
    NOTICES_ENABLED.load(Ordering::Acquire)
}

pub fn set_notices_enabled(on: bool) {
    NOTICES_ENABLED.store(on, Ordering::Release);
}

/// Feed one line through the existing tee assembler WITHOUT any UART output:
/// the log-only path for silenced status notes. The assembler completes on
/// `'\n'` and strips `'\r'` (`console_line.rs`), so appending a bare newline
/// reproduces the framing of a teed `write_line` exactly — a CRLF would be
/// stripped to the same line, and pre-heap lines land in the early ring just
/// like early UART output does.
///
/// Only the kernel's own notices come this way, so they stand in the log also
/// while a line about a patient is worked on (2026-12-24): a name or a path in
/// one goes through `private_line::shown`.
pub fn tee_line(line: &str) {
    private_line::own_notice(|| {
        tee(line.as_bytes());
        tee(b"\n");
    });
}

/// Status-note choke point (2026-10-27): UART `write_line` (auto-teed) when
/// notices are on, log-only via `tee_line` otherwise. The routing rule
/// itself is the pure `console_line::status_note_to_console` so the host
/// test crates cover the decision without mounting this fs/uart-dependent
/// module.
pub fn status_note(msg: &str) {
    if status_note_to_console(notices_enabled()) {
        private_line::own_notice(|| crate::drivers::uart::Uart::new().write_line(msg));
    } else {
        tee_line(msg);
    }
}

/// Lines currently waiting in the heap queue (surfaced via `log stats`).
pub fn queued_lines() -> usize {
    TEE.with_mut(|state| state.q_len)
}

/// Approximate size of the current console.log generation.
pub fn persisted_bytes() -> usize {
    CONSOLE_LOG_BYTES.load(Ordering::Relaxed)
}

fn ensure_target() {
    if fs::resolve_path(CONSOLE_LOG_PATH).ok().flatten().is_none() {
        let _ = fs::create_file_path(CONSOLE_LOG_PATH, b"");
    }
}

fn rotate_if_needed() {
    let approx = CONSOLE_LOG_BYTES.load(Ordering::Relaxed);
    if approx < CONSOLE_LOG_ROTATE_BYTES {
        return;
    }
    // stat-only probe: the rotate decision needs the file size, not its
    // bytes — the pre-2026-10-28 form read the file into a 64 KiB stack
    // buffer just to learn its length.
    let should_rotate = matches!(
        fs::stat_path(CONSOLE_LOG_PATH),
        Ok((_, size)) if size >= CONSOLE_LOG_ROTATE_BYTES as u64
    );

    if should_rotate {
        let _ = fs::delete_path(CONSOLE_LOG_PREV_PATH);
        let _ = fs::rename_path(CONSOLE_LOG_PATH, CONSOLE_LOG_PREV_PATH);
        let _ = fs::create_file_path(CONSOLE_LOG_PATH, b"");
        CONSOLE_LOG_BYTES.store(0, Ordering::Relaxed);
    }
}

fn append_line(line: &str) -> bool {
    rotate_if_needed();
    ensure_target();

    // One EFS2 append per line (2026-11-03 typing-lag fix): text + '\n' as
    // two appends was two synchronous SD commits on the main loop.
    let mut record = Vec::with_capacity(line.len() + 1);
    record.extend_from_slice(line.as_bytes());
    record.push(b'\n');
    if fs::append_file_path(CONSOLE_LOG_PATH, &record).is_err() {
        return false;
    }
    CONSOLE_LOG_BYTES.fetch_add(line.len() + 1, Ordering::Relaxed);
    true
}
