//! Generic gated OS-command bridge (2026-06-04, Phase 2).
//!
//! Lets an agent-led GUI session drive ANY OS function by issuing CLI commands
//! through ONE guarded entry (cli.rs `agent_bridge_exec`).  Safety layers, in
//! order: (1) session context must be set; (2) re-entrancy blocklist refuses
//! interpreter/GUI commands (would corrupt the single-threaded `MicroPython` GC);
//! (3) cli.rs applies the autonomy-tier gate before `execute_command`.
//!
//! This module owns the pure, testable pieces: the opaque session-context
//! pointer and the blocklist.  It deliberately does NOT name `CliState`
//! (defined in cli.rs) — the context is an opaque `*mut u8` that cli.rs casts.

use core::sync::atomic::{AtomicPtr, Ordering};

/// First space-delimited token of `cmd`, with leading ASCII whitespace skipped.
pub fn first_token(cmd: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < cmd.len() && (cmd[start] == b' ' || cmd[start] == b'\t') {
        start += 1;
    }
    let rest = &cmd[start..];
    let end = rest
        .iter()
        .position(|&b| b == b' ' || b == b'\t')
        .unwrap_or(rest.len());
    &rest[..end]
}

/// Interpreter/GUI re-entrant commands are refused to protect the single-
/// threaded `MicroPython` GC (the bridge runs inside the interpreter).
///
/// Comparison is case-INSENSITIVE: command dispatch case-corrects (`GUI` →
/// `gui`) before routing, so a case-sensitive front-door check would let
/// `GUI demo` slip through to `handle_gui_command`.  (Layer 1 — the
/// `in_session()` guard at the GC-touching handlers — is the authoritative
/// defense; this front door is defense-in-depth.)
pub fn is_reentrant_blocked(cmd: &[u8]) -> bool {
    const BLOCKED: &[&[u8]] = &[
        b"python",
        b"script",
        b"gui",
        b"interactive",
        b"run",
        b"open",
        b"desktop",
    ];
    let t = first_token(cmd);
    BLOCKED.iter().any(|b| t.eq_ignore_ascii_case(b))
}

/// Opaque session context (a `*mut CliState` from cli.rs, type-erased here).
/// Set by `run_agent_gui_session` around the synchronous, single-core,
/// foreground Python run; null outside a session.
static BRIDGE_CTX: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());

/// SAFETY: `ptr` must remain valid for the whole session window; the caller
/// (`run_agent_gui_session`) holds `&mut CliState` for the duration and clears
/// the context before returning.
pub fn set_context(ptr: *mut u8) {
    BRIDGE_CTX.store(ptr, Ordering::Release);
}
pub fn clear_context() {
    BRIDGE_CTX.store(core::ptr::null_mut(), Ordering::Release);
}
pub fn context() -> *mut u8 {
    BRIDGE_CTX.load(Ordering::Acquire)
}
pub fn in_session() -> bool {
    !context().is_null()
}
