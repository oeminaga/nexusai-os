# Multi-Agent Runtime — M3 (Operator Gate, Audit, Role Porting) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]`. **Prereq: M0–M2 merged.** Re-verify their symbols before starting.

**Goal:** Make the runtime production-grade and connect it to real work: (M3a) enforce the **operator-autonomy ceiling** (`SpawnError::TierDenied`); (M3b) **audit** every spawn/activate/complete/fail/refuse; (M3c) a **role-handler injection** mechanism so `cli.rs` can register real roles without `agent_runtime` depending on `cli.rs`; (M3d) the first real role — `OsCommand` (deterministic, runs a CLI command via the gated `_os` bridge). The heavier LlmBacked roles (`Synthesize`, `Diagnose`) that need `uart`/foreground-session access are **explicitly deferred to M3e**, which needs its own short design pass (see §M3e).

**Architecture:** `agent_runtime` stays decoupled. cli.rs (1) maps `console_current_autonomy_mode()` → `AgentTier` and calls `set_operator_tier()` before seeding a run; (2) registers role handlers via a function-pointer table. `agent_runtime` enforces the tier ceiling + audits via `crate::kernel::logging::log_security` (a kernel module, no cli.rs coupling). `OsCommand` reads the agent's problem (a command), calls `cli::agent_bridge_exec` (which captures output into a buffer, no `uart` needed), and stores the output as the agent's result.

**Spec:** `docs/superpowers/specs/2026-06-04-multi-agent-runtime-design.md` §6 (safety/audit), §7 (roles/porting).

---

## Conventions
Same as M0. The real roles + console wiring are **boot-verified**; pure logic (tier-ceiling, handler dispatch) is host-tested.

## File Structure
| File | Modify | Responsibility |
|------|--------|----------------|
| `src/kernel/agent_runtime.rs` | Operator-tier ceiling + `TierDenied`; audit hooks; the role-handler table (`set_role_handler`) + dispatch in `run_role`; the `OsCommand` role wrapper (calls an injected handler). |
| `src/kernel/cli.rs` | Map autonomy→`AgentTier` + `set_operator_tier`; register the `OsCommand` handler that calls `agent_bridge_exec`; (M3e) the LlmBacked-role wiring. |
| `tests/kernel_unit_tests.rs` | Mirrors for the tier-ceiling rule + handler-dispatch fallback. |

---

## Task M3a: Operator-autonomy ceiling (`TierDenied`)

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** (mirror):
```rust
// Mirror: a child's tier must be <= the operator ceiling, else TierDenied.
fn m3_tier_ok(child_tier: AgentTier, operator_ceiling: AgentTier) -> bool { child_tier <= operator_ceiling }
#[test]
fn child_tier_capped_by_operator() {
    assert!(m3_tier_ok(AgentTier::Advisory, AgentTier::Staged));
    assert!(m3_tier_ok(AgentTier::Staged, AgentTier::Staged));
    assert!(!m3_tier_ok(AgentTier::Full, AgentTier::Staged)); // exceeds operator -> denied
}
```
- [ ] **Step 2:** `cargo test-host child_tier_capped_by_operator` → PASS.
- [ ] **Step 3:** add `operator_tier: AgentTier` to `AgentRuntime` (default `AgentTier::Advisory`); `pub fn set_operator_tier(&mut self, t: AgentTier)`; in `seed_root` and after the tier-clamp in `spawn_child`, add: `if child_tier > self.operator_tier { return Err(SpawnError::TierDenied); }` (spawn_child) and the equivalent guard in `seed_root` (return None / a typed error if the requested root tier exceeds the ceiling). Update `reset()` to leave `operator_tier` as set by the caller (or reset to Advisory + require cli.rs to re-set it each run — pick the latter for fail-safe; document it).
- [ ] **Step 4-6:** cargo check + test + commit `feat(agent_runtime): operator-autonomy tier ceiling (TierDenied)`.

## Task M3b: Audit hooks

**Files:** Modify `src/kernel/agent_runtime.rs`.

- [ ] **Step 1:** confirm `crate::kernel::logging::log_security(counter, subsystem, action, resource, LogOutcome, detail)` is callable from `agent_runtime` (grep an existing call in `firewall.rs`/`fw_config.rs` for the exact path/signature).
- [ ] **Step 2:** add a private `fn audit(action: &str, detail: &str)` to `agent_runtime` that calls `log_security(arch::aarch64::counter_value(), "agent", action, "runtime", LogOutcome::Info, detail)` (PHI-free — ids/roles/reasons only, never raw `problem` bytes). Call it on: spawn success (`"agent-spawn"`), spawn refusal (`"agent-spawn-deny"` + the `SpawnError` variant), activate (`"agent-activate"`), terminal (`"agent-done"`/`"agent-fail"`). Keep details to `id=N role=.. depth=N` style.
- [ ] **Step 3-5:** cargo check (host tests unaffected — audit is I/O); commit `feat(agent_runtime): PHI-free audit on spawn/activate/complete/fail/refuse`.
  - NOTE: host tests can't link `log_security`; guard the audit calls so the host build still compiles — either `#[cfg(target_os = "none")]` around the body or a no-op fallback. Match how other kernel modules keep host-testability (grep for `cfg(target_os` patterns); if none, the host test crate doesn't compile agent_runtime at all (it's `[[bin]]`-only), so a direct call is fine — verify which.)

## Task M3c: Role-handler injection table

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** (mirror of dispatch-with-fallback):
```rust
// Mirror: if a role has a registered handler use it; else fall back to the
// built-in (demo) dispatch. Represent handler-present as a bool here.
fn m3_dispatch(has_handler: bool, builtin_known: bool) -> &'static str {
    if has_handler { "handler" } else if builtin_known { "builtin" } else { "failed" }
}
#[test]
fn role_dispatch_prefers_registered_handler() {
    assert_eq!(m3_dispatch(true, true), "handler");
    assert_eq!(m3_dispatch(false, true), "builtin");
    assert_eq!(m3_dispatch(false, false), "failed");
}
```
- [ ] **Step 2:** test PASS.
- [ ] **Step 3:** add `pub type RoleHandler = fn(AgentId, &mut AgentRuntime) -> AgentOutcome;` and a `static HANDLERS: Mutex<[Option<RoleHandler>; <num RoleId>]>` (or store handlers in `AgentRuntime`). Add `pub fn set_role_handler(role: RoleId, h: RoleHandler)`. In `run_role`, **first** check for a registered handler for the role and call it; **else** fall back to the built-in demo `match` (M0/M2). This lets cli.rs inject `Synthesize`/`Diagnose`/`OsCommand` while the demo roles keep working with no handler.
- [ ] **Step 4-6:** cargo check + test + commit `feat(agent_runtime): role-handler injection table (cli.rs registers real roles)`.

## Task M3d: `OsCommand` role (first real, deterministic, gated, audited)

**Files:** Modify `src/kernel/agent_runtime.rs` (add `RoleId::OsCommand`), `src/kernel/cli.rs` (register its handler + a way to seed a root from the console).

- [ ] **Step 1:** add `RoleId::OsCommand` (`kind` = `Deterministic`).
- [ ] **Step 2:** in `cli.rs`, write `fn os_command_role(id: AgentId, rt: &mut AgentRuntime) -> AgentOutcome`: copy the agent's `problem` (a CLI command) into a local; call `agent_bridge_exec(&cmd, &mut out)` (the gated `_os` bridge — re-entrancy-guarded, tier-gated, captures output); store the captured output via a runtime setter (`rt.set_result_pub(id, &out[..n])` — add a `pub fn set_result_pub` to agent_runtime since `set_result` is private); return `Done` if rc==0 else `Failed`. Register it at init: `agent_runtime::set_role_handler(RoleId::OsCommand, os_command_role);`.
  - **Important:** the bridge requires `agent_cmd_bridge::in_session()` to be armed. When the runtime drives an `OsCommand` agent, cli.rs must arm the bridge context for the run (set/clear around `run_to_quiescence`, same as `run_agent_gui_session`). Decide: arm for the whole runtime run, or per-OsCommand-step. Per-run is simpler; document it.
- [ ] **Step 3:** add an `agents run "<command>"` console entry (or reuse `agents demo`) that seeds an `OsCommand` root with the command as its problem, arms the bridge, sets the operator tier from `console_current_autonomy_mode()`, runs to quiescence, prints the root's result.
- [ ] **Step 4-6:** cargo check + cargo build + test; commit `feat(agents): OsCommand role over the gated _os bridge`. Boot checklist: `agents run "status"` → the runtime runs one OsCommand agent, captures `status` output into its result, prints it; `agents run "gui demo"` → blocked by the bridge's re-entrancy guard → agent `Failed`.

## Task M3e: LlmBacked roles (Synthesize / Diagnose) — OPEN DESIGN, do NOT implement yet

The `(id, &mut AgentRuntime)` role signature carries no `uart` or foreground-session handle, but synthesizing+running a GUI app and the recovery flow need both. **Before implementing M3e, run a short brainstorm** to choose the role↔context bridge:
- **Option A:** a `agent_runtime` "current-run context" global (like `agent_cmd_bridge`'s `*mut CliState`/uart pointer) set by cli.rs around `run_to_quiescence`, that LlmBacked handlers read. Mirrors the existing bridge pattern; same single-core-synchronous safety argument.
- **Option B:** roles only PRODUCE artifacts (the synthesized script text into `result`) and a Rust-owned post-step in cli.rs runs them with the real `uart`/session — keeps the interpreter launch out of the role.
- **Option C:** Synthesize/Diagnose call only `llm_remote::infer` (no interpreter) and emit the plan/script as `result`; actually running it stays a cli.rs concern.

Recommendation to evaluate at that time: **Option C → B** (roles are pure producers; cli.rs owns interpreter/GUI launch under the existing GC-safe foreground-session guard). This keeps the GC-corruption surface entirely in the already-hardened cli.rs paths and out of the runtime. M3e gets its own spec addendum + plan.

## Self-review
- Spec coverage: §6 operator tier (M3a) + audit (M3b) ✓; §7 role porting — the injection mechanism (M3c) + the first real role (M3d) ✓; Synthesize/Diagnose (§7) honestly deferred to M3e with the open design point named (not faked).
- Type consistency: `set_operator_tier(AgentTier)`, `RoleHandler = fn(AgentId, &mut AgentRuntime) -> AgentOutcome`, `set_role_handler(RoleId, RoleHandler)`, `set_result_pub(AgentId, &[u8])`, `RoleId::OsCommand`. The `OsCommand` handler reuses `cli::agent_bridge_exec(&[u8], &mut [u8]) -> (i32, usize)` (existing) and must arm `agent_cmd_bridge` for the run.
- Honest scope: M3e is flagged as needing its own design pass — this is intentional, not a placeholder. The implementable M3a–M3d are fully specified.
