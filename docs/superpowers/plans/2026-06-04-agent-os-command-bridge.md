# Generic Gated OS-Command Bridge — Implementation Plan (Phase 2)

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`).

**Goal:** Let the agent-led GUI framework cover ALL OS functions (not just firewall) by bridging synthesized GUIs (Mode P) and the agent to the existing CLI command surface through ONE guarded entry, so a generated GUI's actions can drive any subsystem (status, network, storage, ssh, packages, camera, medical, inference, memory, model, workflow, …).

**Architecture (decided with the user):**
- **Generic gated command bridge.** A single `_os.run(cmd)` MicroPython entry routes each command through `console_authorize_delegated_command` — the SAME autonomy-tier gate the agent's own tool-calls use — then `execute_command`, capturing output via the UART intercept. A generated GUI therefore gets **no more authority than the agent itself**, bounded by the operator's autonomy mode.
- **Full access within the autonomy tier** (user's choice): the tier check is the gate; no extra confirm modal beyond what individual commands already do (firewall destructive ops keep their `fw_config` confirm). Read-only commands run freely within tier; privileged commands require the matching tier.
- **Session-scoped:** the bridge only works while a gated agent GUI session is active (context set by `run_agent_gui_session` after its autonomy gate). Outside a session → error.

**CRITICAL SAFETY — re-entrancy blocklist.** The bridge executes inside the MicroPython interpreter during a foreground GUI session. `execute_command` MUST NOT re-enter the interpreter or GUI, or it corrupts the single-threaded MicroPython GC / code_state (the recurring EC=0x25/0x21 crash class — see memory `agent_import_gui_heap_corruption_2026_05_31`, `text_echo_gui_app`). The bridge therefore REFUSES commands whose first token is interpreter/GUI-re-entrant: `python`, `script`, `gui`, `interactive`, `run`, `open`, `desktop`, plus the `nexusos-agent` forms of those. This blocklist is enforced BEFORE the tier gate and is non-negotiable.

**Tech Stack:** Rust no_std (`aarch64-unknown-none`), MicroPython 1.22 C ABI, host tests `cargo test-host`.

**Builds on:** `docs/superpowers/specs/2026-06-04-agent-led-config-gui-design.md` (Phase 1, shipped). Reuses `run_agent_gui_session`, `execute_command` (cli.rs:30317), `console_authorize_delegated_command` / `console_current_autonomy_mode` / `console_delegation_required_tier` / `console_autonomy_allows_tier`, `drivers::uart::{intercept_begin, intercept_end, intercept_overflowed}`, and the existing `_os` MicroPython module (nexusai_mp.c:2769).

---

## Conventions
- Kernel build: `cargo check` (default target aarch64-unknown-none). Full link (validates C + FFI): `cargo build --target aarch64-unknown-none`. C-only: `make build-micropython`.
- Host tests: `cargo test-host`; reimplement pure logic locally in `tests/kernel_unit_tests.rs`.
- Commit on `main`; `cargo fmt` before commit; trailer `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.
- The pre-commit hook runs `cargo check --no-default-features` (skips C) — validate C changes with a micropython build before committing.

## File Structure
| File | Create/Modify | Responsibility |
|------|---------------|----------------|
| `src/kernel/agent_cmd_bridge.rs` | Create | Session context (raw `*mut CliState`), the re-entrancy blocklist (pure), the gated `run(cmd) -> BridgeResult` (blocklist → tier-gate → intercept-capture → execute_command → audit), `set_context`/`clear_context`. |
| `src/kernel/mod.rs` | Modify | `pub mod agent_cmd_bridge;` |
| `src/kernel/cli.rs` | Modify | `run_agent_gui_session` sets/clears the bridge context around each build; expose a thin `pub(crate)` shim so the bridge can call `execute_command` + the `console_*` tier helpers (or move the gate call into cli and have the bridge call a cli function). Teach synthesis prompt + compatibility checker about `_os.run`. |
| `src/kernel/python.rs` | Modify | `nexusai_os_run` FFI (cmd ptr/len + output buffer ptr/cap) → delegates to `agent_cmd_bridge::run`, copies captured output into the buffer; returns status. |
| `micropython_port/nexusai_mp.c` | Modify | Add `os_run` wrapper to the existing `_os` module: calls `nexusai_os_run`, returns `(rc, output_str)` tuple; raises on blocked/denied. |
| `tests/kernel_unit_tests.rs` | Modify | Tests: blocklist classifier, tier-gate decision table, context not-set → refused. |

---

## Task B1: `agent_cmd_bridge` core (blocklist + gated run + audit)

**Files:** Create `src/kernel/agent_cmd_bridge.rs`; Modify `src/kernel/mod.rs`; Test `tests/kernel_unit_tests.rs`.

Design notes for implementer:
- The bridge cannot directly call cli.rs's private `console_*` helpers / `execute_command`. Add to cli.rs a single `pub(crate) fn agent_bridge_exec(cmd: &[u8]) -> bridge::Outcome` that: (1) calls the blocklist check (in agent_cmd_bridge, pub), (2) tier-gates via the existing `console_*` helpers, (3) `drivers::uart::intercept_begin()`, builds `let mut uart = drivers::uart::Uart::new()`, gets `&mut CliState` from the bridge context, calls `execute_command(cmd, &mut uart, state)`, (4) `let out = drivers::uart::intercept_end()`, (5) audits via `logging::log_security(action="agent-os-cmd")`, (6) returns outcome+output. The bridge module owns the context + blocklist (pure, testable); cli.rs owns the exec shim (needs its private helpers). The FFI calls `cli::agent_bridge_exec`.
- Context: `static BRIDGE_CTX: AtomicPtr<CliState>` set by run_agent_gui_session. `run` returns `Refused(NotInSession)` if null.

- [ ] **Step 1: failing tests** (append to tests/kernel_unit_tests.rs):
```rust
// Mirror of agent_cmd_bridge::is_reentrant_blocked (keep in sync).
fn cmd_first_token(cmd: &str) -> &str { cmd.trim().split_whitespace().next().unwrap_or("") }
fn is_reentrant_blocked(cmd: &str) -> bool {
    matches!(cmd_first_token(cmd),
        "python" | "script" | "gui" | "interactive" | "run" | "open" | "desktop")
}
#[test]
fn bridge_blocks_interpreter_and_gui_reentry() {
    assert!(is_reentrant_blocked("python -c 'x'"));
    assert!(is_reentrant_blocked("gui firewall"));
    assert!(is_reentrant_blocked("script run /x.py"));
    assert!(is_reentrant_blocked("interactive"));
    assert!(is_reentrant_blocked("run hello"));
    // allowed (non-reentrant) OS functions:
    assert!(!is_reentrant_blocked("status"));
    assert!(!is_reentrant_blocked("network status"));
    assert!(!is_reentrant_blocked("firewall audit"));
    assert!(!is_reentrant_blocked("storage list"));
}
```
- [ ] **Step 2:** `cargo test-host bridge_blocks_interpreter_and_gui_reentry` → PASS.
- [ ] **Step 3: create `src/kernel/agent_cmd_bridge.rs`:**
```rust
//! Generic gated OS-command bridge (2026-06-04, Phase 2).
//!
//! Lets an agent-led GUI session drive ANY OS function by issuing CLI commands
//! through ONE guarded entry.  Safety rests on three layers, in order:
//!   1. session context  — refuse unless `run_agent_gui_session` set the ctx
//!   2. re-entrancy block — refuse interpreter/GUI commands (would corrupt the
//!      single-threaded MicroPython GC: `python`/`script`/`gui`/`interactive`/…)
//!   3. autonomy tier     — cli.rs gates via console_authorize_delegated_command
//! Then cli.rs runs `execute_command` with UART output captured, and audits.
use crate::kernel::cli_types::CliStateRef; // see note: CliState lives in cli.rs
use core::sync::atomic::{AtomicPtr, Ordering};

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum BridgeRefusal { NotInSession, ReentrantBlocked }

/// First whitespace-delimited token of `cmd`, lowercased compare done by caller.
pub fn first_token(cmd: &[u8]) -> &[u8] {
    let c = crate::kernel::cli::trim_spaces_pub(cmd); // or inline a trim
    let end = c.iter().position(|&b| b == b' ').unwrap_or(c.len());
    &c[..end]
}

/// Interpreter/GUI re-entrant commands are refused (GC-corruption guard).
pub fn is_reentrant_blocked(cmd: &[u8]) -> bool {
    let t = first_token(cmd);
    matches!(t,
        b"python" | b"script" | b"gui" | b"interactive" | b"run" | b"open" | b"desktop")
}

static BRIDGE_CTX: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());

/// SAFETY: ptr must outlive the call window; set/cleared by run_agent_gui_session
/// around the synchronous (single-core, foreground) Python run.
pub fn set_context(state_ptr: *mut u8) { BRIDGE_CTX.store(state_ptr, Ordering::Release); }
pub fn clear_context() { BRIDGE_CTX.store(core::ptr::null_mut(), Ordering::Release); }
pub fn context() -> *mut u8 { BRIDGE_CTX.load(Ordering::Acquire) }
pub fn in_session() -> bool { !context().is_null() }
```
(NOTE to implementer: `CliState` is defined in cli.rs and is not easily nameable cross-module. SIMPLER DESIGN — keep the context as an opaque `*mut u8`/`*mut ()` here; cli.rs casts it back to `*mut CliState` inside `agent_bridge_exec`. Drop the `cli_types` import if you take the opaque-pointer route, which is preferred. `first_token` can inline its own trim rather than calling a cli helper. Keep this module free of cli.rs-private types.)

- [ ] **Step 4:** add `pub mod agent_cmd_bridge;` to `src/kernel/mod.rs`.
- [ ] **Step 5:** `cargo check` → Finished (the module may have unused fns until B2/B3 — warnings OK).
- [ ] **Step 6:** `cargo test-host bridge_blocks_interpreter_and_gui_reentry` → PASS.
- [ ] **Step 7: commit** `feat(agent_cmd_bridge): session ctx + re-entrancy blocklist scaffold`.

## Task B2: cli.rs exec shim + session-context wiring

**Files:** Modify `src/kernel/cli.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** — tier-gate decision mirror:
```rust
// Mirror of the bridge tier decision (keep in sync with console_autonomy_allows_tier).
#[derive(Copy,Clone)] enum Tier { Advisory, Staged, Full }
#[derive(Copy,Clone,PartialEq)] enum Mode { Off, Advisory, Staged, Full }
fn allows(mode: Mode, t: Tier) -> bool {
    match t { Tier::Advisory => mode != Mode::Off,
              Tier::Staged => matches!(mode, Mode::Staged|Mode::Full),
              Tier::Full => mode == Mode::Full }
}
#[test] fn bridge_tier_gate_table() {
    assert!(!allows(Mode::Off, Tier::Advisory));
    assert!(allows(Mode::Staged, Tier::Staged));
    assert!(!allows(Mode::Staged, Tier::Full));
    assert!(allows(Mode::Full, Tier::Full));
}
```
- [ ] **Step 2:** add `pub(crate) fn agent_bridge_exec(cmd: &[u8]) -> i32` to cli.rs:
```rust
/// Executes an OS command on behalf of an agent-led GUI session. Layers:
/// session-ctx -> re-entrancy block -> autonomy tier -> execute_command (output
/// captured) -> audit. Returns 0 on executed, -1 not-in-session, -2 reentrant-
/// blocked, -3 autonomy-denied. Output is captured via the uart intercept and
/// retrievable by the FFI through `drivers::uart::intercept_end()` semantics —
/// see B3 for how output is surfaced (the FFI calls intercept_begin/end around
/// this OR this returns it). Implementer: capture inside here and stash the
/// slice for the FFI, OR refactor so the FFI brackets the intercept. Prefer
/// bracketing INSIDE this fn and copying into a caller buffer via a param.
fn agent_bridge_exec_impl(cmd: &[u8], out: &mut [u8]) -> (i32, usize) {
    use crate::kernel::agent_cmd_bridge as bridge;
    let ctx = bridge::context();
    if ctx.is_null() { return (-1, 0); }
    if bridge::is_reentrant_blocked(cmd) { return (-2, 0); }
    let required = console_delegation_required_tier(cmd);
    if !console_autonomy_allows_tier(console_current_autonomy_mode(), required) {
        return (-3, 0);
    }
    let state: &mut CliState = unsafe { &mut *(ctx as *mut CliState) };
    let mut uart = drivers::uart::Uart::new();
    drivers::uart::intercept_begin();
    execute_command(cmd, &mut uart, state);
    let captured = drivers::uart::intercept_end();
    let n = captured.len().min(out.len());
    out[..n].copy_from_slice(&captured[..n]);
    logging::log_security(arch::aarch64::counter_value(), "agent", "agent-os-cmd", "cli", logging::LogOutcome::Info, "bridge-exec");
    (0, n)
}
/// FFI-facing entry (python.rs calls this).
pub(crate) fn agent_bridge_exec(cmd: &[u8], out: &mut [u8]) -> (i32, usize) {
    agent_bridge_exec_impl(cmd, out)
}
```
(Adapt `logging`/`arch` paths to the file's real imports — grep how firewall.rs / other cli.rs sites call `logging::log_security`.)
- [ ] **Step 3:** in `run_agent_gui_session`, set/clear the bridge context around the WHOLE session (so both Mode R and Mode P builds can use it), right after the autonomy gate / before the loop, and clear on every exit:
```rust
crate::kernel::agent_cmd_bridge::set_context(state as *mut CliState as *mut u8);
// ... existing loop ...
crate::kernel::agent_cmd_bridge::clear_context();
```
Place `clear_context()` immediately before the final `GUI_SESSION_ACTIVE.store(false, ...)` so it runs on every break path. (CliState is borrowed `&mut` by run_agent_gui_session for the whole call, and the Python runs synchronously within it, so the pointer is valid for the window.)
- [ ] **Step 4:** `cargo check` + `cargo build --target aarch64-unknown-none` → Finished.
- [ ] **Step 5:** `cargo test-host bridge_tier_gate_table` → PASS.
- [ ] **Step 6: commit** `feat(cli): agent_bridge_exec (gated OS-cmd exec + capture) + session ctx wiring`.

## Task B3: `_os.run` FFI + MicroPython wrapper

**Files:** Modify `src/kernel/python.rs`, `micropython_port/nexusai_mp.c`.

- [ ] **Step 1:** python.rs FFI (inside `mod mp_ffi`):
```rust
#[no_mangle]
pub unsafe extern "C" fn nexusai_os_run(
    cmd: *const u8, cmd_len: usize,
    out: *mut u8, out_cap: usize,
    out_written: *mut usize,
) -> i32 {
    if cmd.is_null() || cmd_len == 0 { return -3; }
    let cmd_slice = core::slice::from_raw_parts(cmd, cmd_len);
    let out_slice: &mut [u8] = if out.is_null() || out_cap == 0 {
        &mut []
    } else {
        core::slice::from_raw_parts_mut(out, out_cap)
    };
    let (rc, n) = crate::kernel::cli::agent_bridge_exec(cmd_slice, out_slice);
    if !out_written.is_null() { *out_written = n; }
    rc
}
```
- [ ] **Step 2:** nexusai_mp.c — add `os_run` to the `_os` module. Wrapper calls `nexusai_os_run` with a stack buffer (e.g. `char buf[4096]`), builds a `(rc, output_str)` 2-tuple; on rc<0 raise ValueError with a reason ("blocked: interpreter/gui re-entry" for -2, "denied: autonomy tier" for -3, "no session" for -1). Add `{ MP_ROM_QSTR(MP_QSTR_run), MP_ROM_PTR(&os_run_obj) }` to `os_module_globals_table`. Use the file's string-build helpers (`mp_obj_new_str`, `mp_obj_new_tuple`).
- [ ] **Step 3: VALIDATE C:** `make build-micropython` (compiles) then `cargo build --target aarch64-unknown-none` (links FFI↔C). Paste success tails.
- [ ] **Step 4: commit** `feat(os-bridge): _os.run FFI + MicroPython wrapper (gated OS command exec)`.

## Task B4: teach synthesis (prompt + compatibility checker)

**Files:** Modify `src/kernel/cli.rs`.

- [ ] **Step 1:** In `gui_generated_script_is_compatible`, PERMIT `import _os` and `_os.run(` (it is the bridge; do not reject). No method-allowlist needed for `_os` beyond what already exists; ensure `_os.run(` is not flagged.
- [ ] **Step 2:** In `build_remote_python_synthesis_prompt`, add a general block (NOT gated to firewall — this is the all-OS-functions surface): document that a generated GUI may drive OS functions via `_os.run("<cli command>")`, which returns `(rc, output)` where rc==0 means executed; it is gated by the operator's autonomy tier and REFUSES interpreter/GUI commands (`python`, `gui`, `script`, `interactive`, `run`, `open`, `desktop`) — so build dashboards from read commands like `status`, `network status`, `storage list`, `firewall audit`, and apply changes with the subsystem's CLI verbs. Wrap calls in try/except; show `output` on screen; never assume a command succeeded without checking rc.
- [ ] **Step 3:** `cargo check` → Finished.
- [ ] **Step 4: commit** `feat(cli): teach synthesis the _os.run OS-command bridge`.

## Task B5: red-team security review + final verification

- [ ] **Step 1:** Dispatch an adversarial review (per project `make audit` culture): can a synthesized GUI (a) run a command above the operator's autonomy tier? (b) re-enter the interpreter/GUI (GC corruption)? (c) run a command when no session is active? (d) escape the blocklist via leading whitespace / casing / `nexusos-agent python` aliasing? Fix any finding. Verify the blocklist covers `nexusos-agent <reentrant>` forms too if `execute_command` would route them to the interpreter.
- [ ] **Step 2:** `cargo build --target aarch64-unknown-none` + `cargo test-host` → all green.
- [ ] **Step 3:** Update memory (`agent_led_config_gui_2026_06_04.md`): note the generic `_os.run` bridge now covers all OS functions; record the three-layer safety (session-ctx, re-entrancy blocklist, autonomy tier) and that it is gated identically to agent tool-calls.
- [ ] **Step 4: commit** any fixes; boot-checklist handoff (the bridge is integration-only — boot-test `_os.run` from a synthesized GUI).

## Self-review (authoring)
- Covers "all OS functions": yes — any CLI verb reachable via `execute_command`, minus the interpreter/GUI re-entrant set (necessary safety exclusion; documented).
- Security: bridge authority == agent tool-call authority (same `console_authorize_delegated_command` tier logic), session-scoped, audited, re-entrancy-blocked. Matches user's "full access within autonomy tier."
- Re-entrancy: blocklist prevents the documented MicroPython GC/code_state corruption from nested interpreter/GUI launches — the single highest-risk item.
- Open risk to flag at B5: the blocklist must also catch `nexusos-agent python/gui/script/...` and any alias `execute_command` resolves to the interpreter; verify by reading `execute_command`'s dispatch.
