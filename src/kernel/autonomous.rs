//! Autonomous OS-manager agent.
//!
//! A kernel-internal loop that — when enabled by the operator —
//! periodically wakes, snapshots OS health signals, asks the local
//! LLM what to do via the `<thinking>` / `<plan>` / `<action>` /
//! `<reflection>` tag protocol, validates the proposed action against
//! a hard-coded allow-list, and either executes it or escalates to
//! the operator.  The whole loop closes back into AI memory + the
//! audit chain so the next cycle has context and HIPAA review can
//! trace every decision.
//!
//! ## Safety boundary
//!
//! V1 actions are deliberately benign — none of them can touch PHI,
//! reboot the device, mutate RBAC, exfiltrate data, or write outside
//! the AI-memory namespace.  Anything beyond the allow-list MUST be
//! escalated via `alert(text)` so a human approves before action.
//!
//!   ALLOWED:
//!     - `none`                   no intervention needed
//!     - `note: <text>`           record an observation in AI memory
//!     - `alert: <text>`          surface to the operator UART + audit
//!     - `clear_cache: <kind>`    drop the LLM prompt cache (`llm_prompt`)
//!                                or the FS read-ahead cache (`fs_readahead`)
//!     - `suggest: <cmd>`         record a CLI command the operator
//!                                MIGHT run; never executes it
//!
//! Everything else surfaces as a structured `AutonomousError::
//! ActionRejected` which the loop converts into a defensive
//! `alert(...)` so the operator at least sees what the agent wanted
//! to do.
//!
//! ## Off by default
//!
//! `enabled` defaults to `false`.  The operator must call
//! `autonomous::enable()` (via the `autonomous enable` CLI verb)
//! before the loop starts.  Boot does not auto-enable — the device
//! is HIPAA-postured medical kit; an LLM in a feedback loop never
//! runs unprompted without explicit operator authorisation.
//!
//! ## When the tick fires
//!
//! The CLI's idle loop calls `tick_if_due(now_ticks)` whenever the
//! operator isn't actively typing.  If the configured interval has
//! elapsed AND `enabled == true` AND the LLM is loaded, the agent
//! runs one cycle.  Single-threaded by construction — there is no
//! pre-emption, no concurrent inference path, no IRQ-driven entry.

#![allow(dead_code)]

use crate::kernel::agent_tag_scanner::AgentTagScanner;
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::autonomous_parser::{self as parser, AgentAction, CacheKind, ParseError};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

/// Re-export so `cli.rs` can match against the same enum without
/// knowing about the leaf split.
pub use crate::kernel::autonomous_parser::{AgentAction as Action, CacheKind as Cache};

// ────────────────────────────────────────────────────────────────────────
// Configuration
// ────────────────────────────────────────────────────────────────────────

/// Default interval between autonomous ticks.  60 seconds is short
/// enough to catch a memory-pressure spike before it OOMs and long
/// enough that the loop doesn't dominate CPU even on a slow local
/// model.  Operator override via `autonomous interval <secs>`.
pub const DEFAULT_INTERVAL_SECS: u32 = 60;

/// Hard floor on the interval so a typo or rogue script can't pin
/// the LLM to 100% by setting `interval 0`.
pub const MIN_INTERVAL_SECS: u32 = 5;

/// Token budget per autonomous cycle.  256 covers a `<thinking>` +
/// `<plan>` + `<action>` envelope; longer responses get truncated by
/// the engine.  Keeps the worst-case cycle latency bounded.
pub const DEFAULT_MAX_TOKENS: u32 = 256;

/// Configuration record persisted to AI memory under `agent::autonomous_cfg`
/// so the operator's enable / interval choice survives reboot.
#[derive(Copy, Clone)]
struct Config {
    enabled: bool,
    interval_secs: u32,
    max_tokens: u32,
}

impl Config {
    const fn defaults() -> Self {
        Self {
            enabled: false,
            interval_secs: DEFAULT_INTERVAL_SECS,
            max_tokens: DEFAULT_MAX_TOKENS,
        }
    }
}

static CONFIG: Mutex<Config> = Mutex::new(Config::defaults());

/// Tick value of the last successful cycle.  Used by `tick_if_due` to
/// gate re-entry without holding the config lock.  Monotonic — wraps
/// only after 584 years at 1 GHz, which is acceptable.
static LAST_RUN_TICKS: AtomicU64 = AtomicU64::new(0);

/// Re-entry guard.  Set while a cycle is in progress so a back-to-back
/// idle tick doesn't start a second LLM inference on the same
/// engine.  Belt-and-suspenders given the single-threaded design.
/// Released via `InProgressGuard::Drop` so panic-unwind or any early
/// return path cannot leak the lock.
static IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Cycle counter — for diagnostics + the audit chain's `data_hash`
/// field so cycle N's entries can be correlated across the chain.
static CYCLES_RUN: AtomicU32 = AtomicU32::new(0);

/// Consecutive inference-failed cycles since the last success.  Used
/// by the backoff path in `run_once` to auto-disable the loop after
/// `MAX_CONSECUTIVE_FAILURES`, preventing a wedged engine from
/// pinning the CPU on doomed cycles.
static CONSECUTIVE_FAILURES: AtomicU32 = AtomicU32::new(0);

/// CRC32 of the most recently executed *non-`None`* action's content.
/// `run_once` compares against this before persisting / alerting to
/// suppress consecutive identical alerts and notes — a wedged model
/// that emits the same `alert: heap rising` every cycle for an hour
/// would otherwise produce 60 redundant audit + AI-memory entries
/// per hour.  Reset on disable + on successful change-of-action.
static LAST_ACTION_CRC: AtomicU32 = AtomicU32::new(0);

/// Hard backoff cap: after this many consecutive `InferenceFailed`
/// cycles, the agent auto-disables itself and records an audit
/// `Failure` entry so the operator notices.  Five gives enough
/// headroom for a transient stall (model loading, IRQ storm) without
/// burning hours on a wedged session.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;

/// RAII guard that releases the `IN_PROGRESS` atomic on drop.
///
/// Without this, any early-return in `run_once` (or — far more
/// dangerously — a panic unwound through the inference path) would
/// leave `IN_PROGRESS=true` forever, permanently locking out future
/// cycles even after disable+enable.  The guard's Drop runs on every
/// path including unwind, so the lock is always released.
struct InProgressGuard;

impl InProgressGuard {
    /// Try to acquire the re-entry guard.  Returns `None` if a cycle
    /// is already in flight (the caller should bail with
    /// `AutonomousError::AlreadyRunning`).
    fn try_acquire() -> Option<Self> {
        match IN_PROGRESS.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Some(Self),
            Err(_) => None,
        }
    }
}

impl Drop for InProgressGuard {
    fn drop(&mut self) {
        IN_PROGRESS.store(false, Ordering::Release);
    }
}

/// Reusable cycle output buffer.  An 8 KiB Vec was being allocated
/// fresh per cycle — wasteful on a constrained heap that already
/// holds the LLM weights.  Single static lock-protected slot reused
/// across cycles; the lock contention is zero in practice because
/// the autonomous loop is single-threaded by construction.
static CYCLE_OUT_BUF: Mutex<[u8; 8192]> = Mutex::new([0u8; 8192]);

// ────────────────────────────────────────────────────────────────────────
// Errors
// ────────────────────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AutonomousError {
    Disabled,
    AlreadyRunning,
    LlmNotLoaded,
    InferenceFailed,
    /// Model emitted no `<action>` tag at all.  Treated as a soft-fail
    /// — log + skip, don't escalate (an empty cycle is not by itself a
    /// reason to alarm the operator).
    NoActionEmitted,
    /// `<action>` content didn't parse against the allow-list.  Caller
    /// converts this into a defensive `alert("rejected: <kind>")` so
    /// the operator sees what the agent tried.
    ActionRejected(&'static str),
    /// Memory subsystem refused the write (HIPAA gate, store full).
    MemoryError,
    /// Backoff fired: too many consecutive inference failures.  The
    /// agent is auto-disabled at this point so the operator must
    /// explicitly re-enable after diagnosing the cause.
    BackoffEngaged,
}

// ────────────────────────────────────────────────────────────────────────
// OS snapshot
// ────────────────────────────────────────────────────────────────────────

/// Compact view of the OS health signals fed into the LLM prompt.
/// Every field is bounded so the rendered prompt has a fixed maximum
/// length — keeps token cost predictable across cycles.
pub struct OsSnapshot {
    /// `bump_high_water` over heap capacity, scaled 0..=100.
    pub heap_used_pct: u8,
    /// Recent audit-log failures (last `RECENT_AUDIT_WINDOW` entries).
    pub recent_audit_failures: u32,
    /// `true` if a local model is loaded and ready to infer.
    pub llm_loaded: bool,
    /// Monotonic boot tick at snapshot time — lets the agent reason
    /// about uptime trends across cycles when it pulls prior notes
    /// from AI memory.
    pub now_tick: u32,
}

/// How many of the most-recent audit entries `OsSnapshot::current`
/// scans for `result != Success`.  Bounded so the snapshot is cheap.
const RECENT_AUDIT_WINDOW: usize = 32;

impl OsSnapshot {
    pub fn current() -> Self {
        // Heap %: bytes_allocated / (heap_end - heap_start).  We use
        // `bytes_allocated` (the live working set) rather than
        // `bump_high_water` (the peak) so the agent sees the current
        // pressure rather than a stale peak.
        let h = crate::kernel::allocator::heap_stats();
        let cap = h.heap_end.saturating_sub(h.heap_start) as u64;
        let in_use = h.bytes_allocated.saturating_sub(h.bytes_freed);
        let heap_used_pct = if cap == 0 {
            0
        } else {
            ((in_use.saturating_mul(100)) / cap).min(100) as u8
        };

        // Audit failures: scan the last RECENT_AUDIT_WINDOW entries
        // and count those whose result is not Success.  Allocates a
        // small fixed-size buffer; no heap churn per call beyond it.
        let mut recent: [crate::kernel::audit::AuditEntry; RECENT_AUDIT_WINDOW] =
            [Self::empty_audit_entry(); RECENT_AUDIT_WINDOW];
        let n = crate::kernel::audit::AUDIT_LOG.export_recent(&mut recent);
        let mut fails: u32 = 0;
        for entry in recent.iter().take(n) {
            if !matches!(entry.result, AuditResult::Success) {
                fails = fails.saturating_add(1);
            }
        }

        Self {
            heap_used_pct,
            recent_audit_failures: fails,
            llm_loaded: crate::kernel::llm_engine::is_loaded(),
            now_tick: crate::kernel::audit::current_tick(),
        }
    }

    fn empty_audit_entry() -> crate::kernel::audit::AuditEntry {
        crate::kernel::audit::AuditEntry {
            timestamp: 0,
            user_id: 0,
            action: AuditAction::DataRead,
            resource: "",
            result: AuditResult::Success,
            data_hash: 0,
            prev_entry_hash: [0u8; 32],
        }
    }

    /// Render the snapshot into a fixed-format text block the LLM
    /// reads.  Bounded length — about 120 bytes.  Keeping the format
    /// stable across cycles lets the model learn to extract the
    /// fields without instruction tuning.
    pub fn render(&self) -> String {
        // Compact key=val per line — keeps the prompt parseable by
        // the model with minimal token overhead.  Format pinned by
        // the autonomous loop's test fixtures (no spaces around `=`,
        // bool as `0`/`1`).
        let mut out = String::with_capacity(96);
        let _ = write!(
            &mut out,
            "STATE\nheap={}\nfails={}\nllm={}\ntick={}\n",
            self.heap_used_pct,
            self.recent_audit_failures,
            i32::from(self.llm_loaded),
            self.now_tick,
        );
        out
    }
}

// ────────────────────────────────────────────────────────────────────────
// Action allow-list
// ────────────────────────────────────────────────────────────────────────

/// Allow-listed actions + the parser live in `autonomous_parser.rs`
/// (leaf module — host-testable).  Re-export the parse entry so
/// internal callers and tests use the same symbol.
pub fn parse_action(body: &str) -> Result<AgentAction, AutonomousError> {
    parser::parse_action(body)
        .map_err(|ParseError::ActionRejected(k)| AutonomousError::ActionRejected(k))
}

/// Execute an allow-listed action.  Each variant has its own audit
/// trail; the executor returns `Ok` on success and propagates memory-
/// store failures so the caller can decide whether to retry or skip
/// the cycle.
pub fn execute_action(action: &AgentAction, cycle: u32) -> Result<(), AutonomousError> {
    let cycle_hash = cycle; // tiny but unique per cycle for the audit chain
    match action {
        AgentAction::None => {
            audit_log(
                0,
                AuditAction::AgentToolRun,
                "autonomous_none",
                AuditResult::Success,
                cycle_hash,
            );
            Ok(())
        }
        AgentAction::Note(text) => {
            let mut key = String::with_capacity(40);
            let _ = write!(&mut key, "agent::observation::{cycle}");
            crate::kernel::ai_memory::set(0, &key, text.as_bytes(), false)
                .map_err(|_| AutonomousError::MemoryError)?;
            audit_log(
                0,
                AuditAction::AgentToolRun,
                "autonomous_note",
                AuditResult::Success,
                crate::kernel::crypto::crc32(text.as_bytes()),
            );
            Ok(())
        }
        AgentAction::Alert(text) => {
            // The alert is the agent's escape hatch — anything beyond
            // the allow-list ends up here.  Surface it to the
            // operator UART so it cannot be missed, then audit.
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write(b"\r\nautonomous: ALERT - ");
            uart.write(text.as_bytes());
            uart.write(b"\r\n");
            audit_log(
                0,
                AuditAction::AgentToolRun,
                "autonomous_alert",
                AuditResult::Success,
                crate::kernel::crypto::crc32(text.as_bytes()),
            );
            // Also note in AI memory for the operator to review.
            let mut key = String::with_capacity(40);
            let _ = write!(&mut key, "agent::alert::{cycle}");
            let _ = crate::kernel::ai_memory::set(0, &key, text.as_bytes(), false);
            Ok(())
        }
        AgentAction::ClearCache(kind) => {
            // Cache-clear hooks aren't yet exposed by `llm_engine` /
            // `fs`.  V1 silently audited Success for this action even
            // though it did nothing, which would have misled HIPAA
            // review into thinking the agent was acting on memory
            // pressure when it wasn't.  Reject explicitly instead:
            // audit `Failure` so the chain shows the agent tried and
            // was refused, then surface a suggestion the operator
            // can take instead.  Real implementation gated on the
            // engine side exposing a `drop_prompt_cache()` API.
            let (resource, suggest_cmd): (&'static str, &'static str) = match kind {
                CacheKind::LlmPrompt => ("autonomous_clear_llm_prompt_unimpl", "llm cache clear"),
                CacheKind::FsReadahead => {
                    ("autonomous_clear_fs_readahead_unimpl", "fs cache clear")
                }
            };
            audit_log(
                0,
                AuditAction::AgentToolRun,
                resource,
                AuditResult::Failure,
                cycle_hash,
            );
            // Convert into a suggestion the operator can review.
            // Falls through `execute_action` recursively into the
            // Suggest arm so the suggestion is properly persisted +
            // audited; bounded by V1 having no cyclic action types.
            execute_action(
                &AgentAction::Suggest(alloc::string::String::from(suggest_cmd)),
                cycle,
            )?;
            // Return Ok so the cycle isn't marked as a hard failure —
            // we did something useful (recorded a suggestion).  The
            // Failure audit entry above is the load-bearing signal.
            Ok(())
        }
        AgentAction::Suggest(cmd) => {
            let mut key = String::with_capacity(40);
            let _ = write!(&mut key, "agent::suggestion::{cycle}");
            crate::kernel::ai_memory::set(0, &key, cmd.as_bytes(), false)
                .map_err(|_| AutonomousError::MemoryError)?;
            audit_log(
                0,
                AuditAction::AgentToolRun,
                "autonomous_suggest",
                AuditResult::Success,
                crate::kernel::crypto::crc32(cmd.as_bytes()),
            );
            Ok(())
        }
    }
}

// ────────────────────────────────────────────────────────────────────────
// Cycle runner
// ────────────────────────────────────────────────────────────────────────

/// Build the system prompt the agent runs against.  Short by design
/// — `TinyLlama` / Gemma 2 2B follow long instructions weakly.  The
/// snapshot fields are referenced by their fixed names so the model
/// can learn the schema by example.
fn build_prompt(snapshot: &OsSnapshot) -> String {
    // Compressed deliberately.  The action menu IS load-bearing —
    // the parser rejects anything not in this list, so the keywords
    // must appear verbatim.  Everything else (tone, structure tags,
    // "be brief") is reduced to keywords / symbols.  Each per-cycle
    // call pays the prompt-eval cost in full, so this string is the
    // hottest token-cost line in the autonomous loop.
    let mut out = String::with_capacity(512);
    out.push_str(
        "NexusAI OS health agent. Emit exactly one:\n\
         <action>none</action> | <action>note: TXT</action> | \
         <action>alert: TXT</action> | <action>clear_cache: llm_prompt</action> | \
         <action>clear_cache: fs_readahead</action> | <action>suggest: CMD</action>\n\
         Optional: <thought> <task> <thinking> <plan> <reflection> <summary>.\n",
    );
    out.push_str(&snapshot.render());
    out
}

/// Run one cycle: snapshot → infer → parse → execute → reflect.
/// Returns whether an action was actually executed (`Ok(true)` = ran,
/// `Ok(false)` = no-op cycle, `Err` = something blocked the cycle).
///
/// Production-hardened invariants this function upholds:
///   * `IN_PROGRESS` is released on every path — including unwind —
///     via the RAII `InProgressGuard`.  Bare `store(false)` calls in
///     the previous V1 leaked the lock if any branch panicked.
///   * After `MAX_CONSECUTIVE_FAILURES` failed inference cycles in a
///     row, the agent auto-disables itself (`disable()` + audit
///     `BackoffEngaged`) so a wedged engine can't pin the CPU on
///     doomed cycles indefinitely.
///   * Identical consecutive actions (same CRC32 of action text) are
///     collapsed to one audit + memory entry per change.  The
///     `LAST_ACTION_CRC` atomic tracks the last accepted action.
pub fn run_once(now_ticks: u64) -> Result<bool, AutonomousError> {
    if !crate::kernel::llm_engine::is_loaded() {
        return Err(AutonomousError::LlmNotLoaded);
    }
    // RAII re-entry guard — released on every exit path including
    // unwind, fixing the V1 leak where any panic inside inference
    // left IN_PROGRESS=true forever.
    let Some(_guard) = InProgressGuard::try_acquire() else {
        return Err(AutonomousError::AlreadyRunning);
    };

    let snapshot = OsSnapshot::current();
    let prompt = build_prompt(&snapshot);
    let cycle = CYCLES_RUN.fetch_add(1, Ordering::Relaxed);
    let max_tokens = CONFIG.lock().max_tokens as usize;

    let mut scanner = AgentTagScanner::new();
    let infer_result = {
        // Output buffer is a static lock-protected slot reused across
        // cycles — the V1 path allocated a fresh 8 KiB Vec per cycle,
        // wasteful on a constrained heap that already holds the LLM
        // weights.  The mutex is uncontended in single-threaded use;
        // the cost is one atomic CAS per cycle.
        let mut out_buf = CYCLE_OUT_BUF.lock();
        let mut silent_sink = |_bytes: &[u8]| {};
        let r = crate::kernel::llm_engine::infer_with_token_stream(
            &prompt,
            max_tokens,
            now_ticks,
            &mut out_buf[..],
            |_| Ok(()),
            |bytes: &[u8]| scanner.feed(bytes, &mut silent_sink),
        );
        scanner.flush(&mut silent_sink);
        r
    };

    let inference_ok = infer_result.is_ok();
    audit_log(
        0,
        AuditAction::AgentRequest,
        "autonomous_cycle",
        if inference_ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        cycle,
    );

    if !inference_ok {
        // Failure-backoff: increment the consecutive-fail counter,
        // and if it crosses the threshold auto-disable the loop so
        // the operator can investigate.  Success below resets the
        // counter to zero.
        let fails = CONSECUTIVE_FAILURES.fetch_add(1, Ordering::Relaxed) + 1;
        if fails >= MAX_CONSECUTIVE_FAILURES {
            // Disable in place so the audit chain shows the auto-
            // disable came from the backoff path, not an operator.
            CONFIG.lock().enabled = false;
            audit_log(
                0,
                AuditAction::ConfigChange,
                "autonomous_backoff_disable",
                AuditResult::Failure,
                fails,
            );
            persist_config();
            return Err(AutonomousError::BackoffEngaged);
        }
        return Err(AutonomousError::InferenceFailed);
    }
    // Inference succeeded — reset the consecutive-failure counter so
    // a transient stall doesn't accumulate toward the backoff cap
    // across days of healthy operation.
    CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);

    let captures = scanner.take_captures();

    // Find the <action> capture.  Multiple actions in one cycle is
    // not supported in V1 — take the first.  Empty cycles still
    // produce a "<action>none</action>" by convention.
    let action_body: &[u8] = captures
        .iter()
        .find(|c| c.name == "action")
        .map_or(&[], |c| c.content.as_slice());
    let Ok(action_text) = core::str::from_utf8(action_body) else {
        return Err(AutonomousError::ActionRejected("non_utf8_action"));
    };

    if action_text.trim().is_empty() {
        LAST_RUN_TICKS.store(now_ticks, Ordering::Release);
        return Err(AutonomousError::NoActionEmitted);
    }

    // Dedup: if this action's CRC matches the last one we executed,
    // collapse it.  Prevents a wedged model emitting the same alert
    // every cycle from spamming the audit chain.  `None` actions are
    // exempt — a steady stream of "everything healthy" cycles is
    // expected and each one ought to be visible.
    let crc = crate::kernel::crypto::crc32(action_text.as_bytes());
    let parsed = parse_action(action_text);
    let is_none = matches!(parsed, Ok(AgentAction::None));
    let is_dup = !is_none && crc == LAST_ACTION_CRC.load(Ordering::Relaxed);

    let execute_result = if is_dup {
        // Log the dedup once per occurrence (resource carries the
        // CRC) but skip the actual execute_action — no audit-chain
        // pollution for repeated identical alerts/notes.
        audit_log(
            0,
            AuditAction::AgentToolRun,
            "autonomous_dedup",
            AuditResult::Success,
            crc,
        );
        Ok(false)
    } else {
        match &parsed {
            Ok(action) => {
                let r =
                    execute_action(action, cycle).map(|()| !matches!(action, AgentAction::None));
                if r.is_ok() && !is_none {
                    LAST_ACTION_CRC.store(crc, Ordering::Relaxed);
                }
                r
            }
            Err(e) => {
                // Convert any rejection into a defensive alert so the
                // operator sees what the agent wanted to do — failing
                // closed beats failing silent.  Rejected actions don't
                // update LAST_ACTION_CRC, so a model repeatedly trying
                // forbidden actions still emits one alert per attempt.
                let kind = match e {
                    AutonomousError::ActionRejected(k) => k,
                    _ => "unknown",
                };
                let mut msg = String::with_capacity(64);
                let _ = write!(
                    &mut msg,
                    "autonomous: rejected agent action ({}): {}",
                    kind,
                    action_text.trim()
                );
                let _ = execute_action(&AgentAction::Alert(msg), cycle);
                Err(*e)
            }
        }
    };

    // Single-slot persistence for the agent's structured captures so
    // the next cycle's recent_for_prompt pulls in the freshest
    // context: declared task, committed plan, self-review, and the
    // closing summary.  Each is overwritten when a fresh tag of the
    // same kind shows up in a later cycle — bounding the AI-memory
    // footprint while preserving the most recent state of mind.
    for (tag_name, key) in [
        ("thought", "agent::last_thought"),
        ("task", "agent::last_task"),
        ("plan", "agent::last_plan"),
        ("reflection", "agent::last_reflection"),
        ("summary", "agent::last_summary"),
    ] {
        if let Some(cap) = captures.iter().find(|c| c.name == tag_name) {
            let _ = crate::kernel::ai_memory::set(0, key, &cap.content, false);
        }
    }

    // ── ReAct observation pass ───────────────────────────────────────
    // For state-changing actions (clear_cache) and forward-looking
    // actions (suggest), give the model one extra turn to OBSERVE what
    // happened and emit a reflective follow-up.  The second pass is
    // constrained to <action>none</action> | <action>note: TXT</action>
    // — the agent can annotate but cannot escalate to another
    // clear_cache, alert, or suggest.  That keeps the cycle bounded
    // (single re-inference, narrower action surface) while giving the
    // operator a "did the action help?" trace in the audit chain.
    //
    // Skipped when:
    //   * dedup short-circuited the action (nothing new happened),
    //   * the first action was None/Note/Alert (already passive or
    //     self-explanatory — nothing for the model to reflect on),
    //   * the first execute_action returned Err (the cycle already
    //     failed; piling on a second inference wastes tokens).
    let wants_observation = !is_dup
        && execute_result.is_ok()
        && matches!(
            parsed,
            Ok(AgentAction::ClearCache(_) | AgentAction::Suggest(_))
        );
    if wants_observation {
        run_observation_pass(&prompt, action_text.trim(), max_tokens, now_ticks, cycle);
    }

    LAST_RUN_TICKS.store(now_ticks, Ordering::Release);
    execute_result
    // `_guard` drops here — IN_PROGRESS released regardless of return path.
}

/// `ReAct` second pass — give the model one turn to observe the result
/// of the first-pass action and emit a follow-up note.
///
/// Best-effort: any failure inside this function is audited and
/// dropped silently.  It MUST NOT touch the consecutive-failure
/// counter or escalate to the backoff path — the canonical action
/// already executed and the cycle is conceptually complete by now.
fn run_observation_pass(
    base_prompt: &str,
    action_text: &str,
    max_tokens: usize,
    now_ticks: u64,
    cycle: u32,
) {
    // Observation text — short, structured, audit-safe.  CRC32 of this
    // string lands in the audit chain so the operator can correlate
    // observation entries with their follow-up notes.
    let mut observation = String::with_capacity(64);
    let _ = write!(&mut observation, "action={action_text} status=success");
    let _ =
        crate::kernel::ai_memory::set(0, "agent::last_observation", observation.as_bytes(), false);

    // Second-pass prompt: original system prompt + the action the
    // first pass committed to + the observation + a narrow follow-up
    // menu.  No fresh state block — the observation is about what we
    // just did, not a re-snapshot of the OS.
    let mut obs_prompt = String::with_capacity(base_prompt.len() + observation.len() + 192);
    obs_prompt.push_str(base_prompt);
    obs_prompt.push_str("\n<action>");
    obs_prompt.push_str(action_text);
    obs_prompt.push_str("</action>\n<observation>");
    obs_prompt.push_str(&observation);
    obs_prompt.push_str("</observation>\n");
    obs_prompt.push_str(
        "After observing, emit ONE follow-up:\n\
         <action>none</action> | <action>note: TXT</action>\n",
    );

    // Half budget for the follow-up — it only needs to emit a short
    // note or "none".  Reusing CYCLE_OUT_BUF is safe: the first
    // inference fully released the lock when its block ended.
    let follow_up_budget = (max_tokens / 2).max(32);
    let mut obs_scanner = AgentTagScanner::new();
    let obs_result = {
        let mut out_buf = CYCLE_OUT_BUF.lock();
        let mut silent_sink = |_bytes: &[u8]| {};
        let r = crate::kernel::llm_engine::infer_with_token_stream(
            &obs_prompt,
            follow_up_budget,
            now_ticks,
            &mut out_buf[..],
            |_| Ok(()),
            |bytes: &[u8]| obs_scanner.feed(bytes, &mut silent_sink),
        );
        obs_scanner.flush(&mut silent_sink);
        r
    };

    audit_log(
        0,
        AuditAction::AgentRequest,
        "autonomous_observation",
        if obs_result.is_ok() {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        cycle,
    );
    if obs_result.is_err() {
        return;
    }

    let obs_captures = obs_scanner.take_captures();
    let follow_body: &[u8] = obs_captures
        .iter()
        .find(|c| c.name == "action")
        .map_or(&[], |c| c.content.as_slice());
    let Ok(follow_text) = core::str::from_utf8(follow_body) else {
        return;
    };
    if follow_text.trim().is_empty() {
        return;
    }

    // Narrow allow-list for the second pass: None | Note only.
    // Anything else (clear_cache, alert, suggest) gets silently
    // dropped — the agent cannot use the observation turn to escalate
    // past the safety boundary the first pass already cleared.
    let Ok(follow_action) = parse_action(follow_text) else {
        return;
    };
    match &follow_action {
        AgentAction::None => {
            let _ = execute_action(&follow_action, cycle);
        }
        AgentAction::Note(text) => {
            let _ = crate::kernel::ai_memory::set(
                0,
                "agent::last_follow_up_note",
                text.as_bytes(),
                false,
            );
            let _ = execute_action(&follow_action, cycle);
        }
        _ => {}
    }
}

/// Idle-loop hook.  Returns whether the cycle ran.  No-op when
/// disabled, not yet due, the LLM is loading, a previous cycle is
/// still in flight, or the timer frequency is unknown.
pub fn tick_if_due(now_ticks: u64) -> bool {
    let cfg = *CONFIG.lock();
    if !cfg.enabled {
        return false;
    }
    let last = LAST_RUN_TICKS.load(Ordering::Acquire);
    // Convert interval seconds to ticks via the kernel timer
    // frequency.  If the frequency is 0 / unknown (some hosts during
    // very early boot before generic-timer init completes) we REFUSE
    // to schedule rather than treating `now_ticks` as seconds — the
    // V1 fallback (`.max(1)`) would have caused the agent to fire on
    // every idle tick, which is catastrophic.
    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq == 0 {
        return false;
    }
    let interval_ticks = u64::from(cfg.interval_secs).saturating_mul(freq);
    if now_ticks.saturating_sub(last) < interval_ticks {
        return false;
    }
    if IN_PROGRESS.load(Ordering::Acquire) {
        return false;
    }
    matches!(run_once(now_ticks), Ok(true | false))
}

/// Force an immediate cycle regardless of the interval gate.  Used by
/// `autonomous run-now` to validate the loop on demand.  Still
/// respects the `enabled` flag and the re-entry guard.
pub fn run_now(now_ticks: u64) -> Result<bool, AutonomousError> {
    if !CONFIG.lock().enabled {
        return Err(AutonomousError::Disabled);
    }
    run_once(now_ticks)
}

// ────────────────────────────────────────────────────────────────────────
// Config + persistence
// ────────────────────────────────────────────────────────────────────────

/// Return a snapshot of the runtime config + counters.
pub fn status() -> (bool, u32, u32, u32, u64) {
    let cfg = CONFIG.lock();
    (
        cfg.enabled,
        cfg.interval_secs,
        cfg.max_tokens,
        CYCLES_RUN.load(Ordering::Relaxed),
        LAST_RUN_TICKS.load(Ordering::Relaxed),
    )
}

pub fn enable() {
    {
        let mut cfg = CONFIG.lock();
        cfg.enabled = true;
    }
    // Re-enable starts from a clean slate: clear any stale dedup
    // CRC + failure counter from a previous wedged session so the
    // operator's explicit re-enable acts like a true reset.
    LAST_ACTION_CRC.store(0, Ordering::Relaxed);
    CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);
    audit_log(
        0,
        AuditAction::ConfigChange,
        "autonomous_enable",
        AuditResult::Success,
        0,
    );
    persist_config();
}

pub fn disable() {
    {
        let mut cfg = CONFIG.lock();
        cfg.enabled = false;
    }
    // Clear the dedup state so a fresh enable doesn't suppress the
    // first action by matching against a stale CRC from before.
    LAST_ACTION_CRC.store(0, Ordering::Relaxed);
    CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);
    audit_log(
        0,
        AuditAction::ConfigChange,
        "autonomous_disable",
        AuditResult::Success,
        0,
    );
    persist_config();
}

pub fn set_interval_secs(secs: u32) -> Result<(), AutonomousError> {
    if secs < MIN_INTERVAL_SECS {
        return Err(AutonomousError::ActionRejected("interval_too_small"));
    }
    {
        let mut cfg = CONFIG.lock();
        cfg.interval_secs = secs;
    }
    audit_log(
        0,
        AuditAction::ConfigChange,
        "autonomous_interval",
        AuditResult::Success,
        secs,
    );
    persist_config();
    Ok(())
}

/// Serialise the config into a 3-byte form (enabled u8, interval u16)
/// and write it to AI memory so the operator's enable / interval
/// choice survives reboot.  Best-effort — failures are swallowed; the
/// in-RAM state is authoritative for the current boot.
fn persist_config() {
    let cfg = *CONFIG.lock();
    let mut buf = [0u8; 7];
    buf[0] = u8::from(cfg.enabled);
    buf[1..3].copy_from_slice(&(cfg.interval_secs as u16).to_le_bytes());
    buf[3..7].copy_from_slice(&cfg.max_tokens.to_le_bytes());
    let _ = crate::kernel::ai_memory::set(0, "agent::autonomous_cfg", &buf, false);
}

/// Restore persisted config from AI memory.  Called from `init()`.
fn restore_config() {
    let Ok(Some(buf)) = crate::kernel::ai_memory::get(0, "agent::autonomous_cfg") else {
        return;
    };
    if buf.len() < 7 {
        return;
    }
    let enabled = buf[0] != 0;
    let interval = u32::from(u16::from_le_bytes([buf[1], buf[2]]));
    let max_tok = u32::from_le_bytes([buf[3], buf[4], buf[5], buf[6]]);
    let mut cfg = CONFIG.lock();
    cfg.enabled = enabled;
    cfg.interval_secs = interval.max(MIN_INTERVAL_SECS);
    cfg.max_tokens = if max_tok == 0 {
        DEFAULT_MAX_TOKENS
    } else {
        max_tok
    };
}

/// One-time boot init.  Restores the persisted config (default = off)
/// so the operator's prior enable / disable choice carries forward.
/// Safe to call after `ai_memory::init()`.
pub fn init() {
    restore_config();
}

// Tests for the parser live in `autonomous_parser.rs`'s sibling host
// test module (`kernel_unit_tests::autonomous_parser_tests`); the full
// cycle needs the LLM engine which the host test harness does not boot.
