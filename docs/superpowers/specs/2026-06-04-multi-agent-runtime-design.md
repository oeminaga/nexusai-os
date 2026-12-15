# Multi-Agent Runtime — LLM Gate Agent + Recursive Spawning

- **Date:** 2026-06-04
- **Status:** Approved design, pending implementation plan (build M0 first)
- **Scope:** A generic on-device multi-agent runtime for NexusAI OS: agents are first-class registered entities, a **Gate Agent** (LLM-driven) decides which agent activates next, and any agent can **spawn child agents** (escalate / decompose / fix-blocker) to solve a problem — all under hard, runtime-enforced safety bounds.
- **References (do not duplicate):**
  - `src/kernel/agent_control.rs` — `AutonomyMode`, the Core-3 agent worker, `request_tick`/`set_agent_worker_active`/`suspend_for_foreground_gui`, `BackgroundJobKind`, planner decisions.
  - `src/kernel/cli.rs` — the `recov` recovery engine (`RecoverySource`, `ErrorClass` = Deterministic/Complex/Unrecoverable, `RecoveryPhase`, adapters), `console_authorize_delegated_command` / `console_current_autonomy_mode` / `console_delegation_required_tier` / `console_autonomy_allows_tier`, `note_agent_action`, `agent_bridge_exec` (the gated `_os` bridge), `run_agent_gui_session`.
  - `src/kernel/agent_cmd_bridge.rs` — `in_session()` re-entrancy guard pattern; the gated-command bridge.
  - `src/kernel/agent_ui.rs` — pure-Rust panels for observability.
  - Memory: single-threaded MicroPython GC = no concurrent interpreter use (the recurring EC=0x25/0x21 crash class); `logging::log_security` audit; reimplement-locally host-test convention.

---

## 1. Goal & locked decisions

Turn the OS's several ad-hoc agent behaviors (console synthesis, recovery loop, the `_os`/firewall bridge, the agent_control planner) into ONE runtime where agents are first-class, a Gate Agent schedules them, and agents recursively spawn helpers — bounded so the system can never run away or escalate authority.

**Locked decisions (from brainstorming):**
1. **Generic multi-agent runtime** — agents are first-class registered entities (id, role, parent, depth, tier, budget, state); the Gate Agent is the scheduler; any agent can spawn children (an agent tree).
2. **Typed roles** — each role is either **Deterministic** (pure Rust) or **LlmBacked** (issues a role-prompted LLM call). One uniform runtime; GC/interpreter-touching agents are serialized.
3. **LLM-driven Gate** — the Gate Agent is an LLM that *proposes* which ready agent runs next; the **runtime clamps and enforces** all limits (the LLM never overrides caps/tier). Deterministic FIFO fallback when the LLM is unavailable or proposes something invalid.
4. **Uniform spawn semantics** — escalate / decompose / fix-blocker are the same mechanism; a child carries `problem` + `context` + `relation`-to-parent; the parent resumes with the child's result.
5. **Structural + budget caps + non-escalating authority**, fully audited.

**Confirmed execution model:** **cooperative single-agent execution** (one agent runs to a yield point at a time, no preemption, no parallel cross-core agents in v1) — this is what makes interpreter/GC serialization automatic. The Gate is a **role within** the runtime that proposes-but-cannot-override the caps.

## 2. Data model (`src/kernel/agent_runtime.rs`)

One static runtime instance, owned by the agent worker / Core 0.

- `RoleId` — index into a fixed role registry.
- `RoleKind` = `Deterministic | LlmBacked`.
- `Role` trait/table entry: `kind() -> RoleKind`, `run(agent: &mut Agent, rt: &mut AgentRuntime) -> AgentOutcome`.
- `AgentState` = `Ready | Running | Waiting | Done | Failed`. `Waiting` = blocked on one or more spawned children; a `Waiting` parent becomes `Ready` again once **all** of its children are terminal (`Done`/`Failed`), with their results available — this covers both single-child (escalate/blocker) and multi-child (decompose) cases uniformly.
- `Relation` = `Escalate | Decompose | Blocker`.
- `Agent` (fixed-size, stored in `AGENTS: [AgentSlot; MAX_AGENTS]`):
  `id: u32`, `role: RoleId`, `parent: Option<u32>`, `depth: u8`, `tier: ConsoleDelegationTier`, `budget: u32`, `state: AgentState`, `relation: Relation`, `problem: [u8; PROBLEM_MAX]` + len, `context: [u8; CTX_MAX]` + len, `result: [u8; RESULT_MAX]` + len, `spawn_signature: u32` (for the no-progress guard).
- `AgentRuntime`: the `AGENTS` array, a ready-queue (slot indices), `live_count`, `spawned_total`, the global `step_budget_remaining`, and a `next_id` counter.

`AgentOutcome` (returned by `Role::run`) = `Done(result) | Failed(reason) | Spawn(SpawnSpec) | Yield` where `SpawnSpec = { role, problem, context, relation, tier_request, budget_request }`.

## 3. Execution model — cooperative scheduler

Runs on the agent worker core via the existing `request_tick` handoff (falls back to inline on single-core/test builds), and is **suspended during a foreground GUI session** (reuse `suspend_for_foreground_gui` semantics) so it never races the GUI.

Scheduler loop (one iteration per tick slice):
1. If ready-set empty or `step_budget_remaining == 0` → stop (report).
2. **Gate** picks the next ready agent (§4). Clamp to a valid ready index; FIFO fallback otherwise.
3. Mark `Running`, decrement `step_budget_remaining`, call `role.run(agent, rt)`.
4. Handle `AgentOutcome`:
   - `Done(result)` / `Failed(reason)` → store result/reason, set terminal state; if its `parent` is `Waiting` and ALL the parent's children are now terminal, set the parent `Ready` (results available; it decides retry/escalate/stop/aggregate).
   - `Spawn(spec)` → `spawn_child(...)` (§5); the parent → `Waiting` (it may emit several `Spawn` outcomes across yields to fan out a decompose before any child completes); on refusal the parent gets a `SpawnError` and continues this step.
   - `Yield` → back to `Ready` (cooperative re-entry).

Because exactly one agent runs per iteration, **at most one agent touches the LLM/interpreter at any time** — concurrency hazard eliminated by construction. LlmBacked roles call the existing gated LLM path; command-running roles use `agent_bridge_exec` (already re-entrancy-guarded).

## 4. The Gate Agent (LLM, clamped)

A distinguished `LlmBacked` role. Input: a compact serialization of the ready agents (id, role, depth, tier, one-line problem, state). Output: the chosen ready agent's id, or "stop". The runtime **clamps**: the id must be in the current ready-set and within caps; any invalid/missing answer → deterministic FIFO (lowest depth first, then FIFO). The Gate's LLM call draws from `step_budget_remaining` like any other. **M0 ships a deterministic Gate** (FIFO/lowest-depth); **M1** swaps in the LLM call behind the same `pick_next(ready) -> Option<AgentId>` interface, so the scheduler is unchanged.

The Gate proposes ordering/activation only; it can never raise an agent's tier, exceed caps, or activate a non-ready agent.

## 5. Spawning — `spawn_child`

`spawn_child(parent: AgentId, spec: SpawnSpec) -> Result<AgentId, SpawnError>`, enforcing in order (first failure returns the typed error; nothing is allocated):
1. `live_count < MAX_AGENTS` else `Err(TooMmany)`.
2. `parent.depth + 1 <= MAX_DEPTH` else `Err(TooDeep)`.
3. `parent.budget > 0` else `Err(NoBudget)`; child budget = `min(spec.budget_request, parent.budget)`, deducted from the parent (budget is *donated*, not created).
4. `child.tier = min(spec.tier_request, parent.tier)` — **non-escalating** (and the role's own `console_delegation_required_tier` must be allowed at the operator's `console_current_autonomy_mode`, else `Err(TierDenied)`).
5. No-progress guard: `spawn_signature = hash(role, problem)`; if the parent chain already contains ≥ `NO_PROGRESS_N` ancestors with the same signature → `Err(NoProgress)`.

On success: allocate a slot, set `parent`, `depth+1`, copy `problem`/`context`/`relation`, enqueue `Ready`, audit `agent-spawn`. The three patterns differ only in what the caller puts in `problem`/`context`/`relation` (parent problem+failure for Escalate; a sub-problem for Decompose; the blocker description for Blocker). Decompose may spawn several children (each checked); the parent waits for all and aggregates results.

## 6. Safety (hard, runtime-enforced; the LLM only proposes)

- `MAX_AGENTS = 32` (live), `MAX_DEPTH = 6`, `NO_PROGRESS_N = 2`, a per-run global `STEP_BUDGET` (default e.g. 256 steps) drawn down by every scheduled step and every LLM/gate call; spawning donates parent budget. *(All tunable consts; defaults stated for review.)*
- **Non-escalating authority:** `child.tier ≤ parent.tier ≤ operator autonomy`. Every role activation that runs a command/LLM still passes the existing autonomy gate.
- **No new concurrency:** cooperative single-agent execution; suspended during foreground GUI sessions; agents that run the interpreter go through the already-guarded paths.
- **Audit:** spawn / activate / complete / fail / refuse → `logging::log_security` + `note_agent_action`. PHI-free (ids, roles, classes, reasons — never raw problem PHI in the security log).
- **Fail-closed:** budget/cap exhaustion → graceful stop + a summary; never panic. Gate LLM unavailable → FIFO.

## 7. Roles (typed) & how existing capabilities map (M3)

- **Deterministic** roles (M0 demo + later): e.g. `Classify` (maps a problem to a target role), `LoadModel` (blocker-fixer), the firewall Mode-R driver.
- **LlmBacked** roles: `Gate` (M1), `Synthesize` (GUI/script synthesis), `Diagnose` (recovery).
- **M3 porting:** console synthesis → a `Synthesize` role; recovery adapters → a `Diagnose`/recovery role; the `_os`/firewall bridge becomes an agent *action* available to roles (via `agent_bridge_exec`). The console flow asks the runtime to seed a root agent instead of calling those directly.

## 8. Observability — `agents` CLI verb

`agents` (and `nexusos-agent agents`): list live agents (`id role parent depth tier state budget`), print the tree, and the last N transitions; `agents tree` renders the parent/child graph; the pure-Rust `agent_ui` can show it on a display. Backed by the audit trail.

## 9. Milestones (each bootable + host-tested)

- **M0 — walking skeleton (no LLM):** the `agent_runtime` module (types, `AGENTS` registry, ready-queue), the cooperative scheduler, a **deterministic** Gate (`pick_next` = lowest-depth/FIFO), `spawn_child` with all caps/tier/budget/no-progress checks, 2 demo Deterministic roles that exercise spawn (one decomposes, one fix-blocker), the `agents` verb, and host tests for the registry/scheduler/caps/spawn state machine. Fully provable with no model.
- **M1 — LLM Gate:** the `Gate` LlmBacked role behind the unchanged `pick_next` interface + gate-call budgeting + FIFO fallback.
- **M2 — full spawn patterns:** escalate/decompose/fix-blocker end to end, parent-resume-with-aggregated-results, the no-progress guard active.
- **M3 — port existing agents to roles:** console synthesis, recovery, and the `_os`/firewall bridge run as roles behind the runtime; the Gate is wired into the console flow.

## 10. Error handling / testing / out-of-scope

- **Errors:** `SpawnError` (TooMany/TooDeep/NoBudget/TierDenied/NoProgress) → agent `Failed(reason)` → parent decides; out-of-budget → stop + report; Gate LLM down → FIFO; never panic.
- **Testing:** host tests (reimplement-locally) for `spawn_child` cap/tier/budget logic, the no-progress hash guard, the scheduler state transitions (Ready→Running→Done/Failed/Waiting→resume), and `pick_next` FIFO/lowest-depth. LLM Gate + interpreter-touching roles are boot-verified (QEMU/HW) with a manual checklist.
- **Out of scope (v1):** cross-reboot persistence of the agent tree; parallel cross-core agent execution; runtime user-authored roles; an agent "marketplace". Roles are a compile-time registry in v1.

## 11. Open defaults for review
`MAX_AGENTS=32`, `MAX_DEPTH=6`, `NO_PROGRESS_N=2`, `STEP_BUDGET≈256`, bounded buffer sizes (`PROBLEM_MAX`/`CTX_MAX`/`RESULT_MAX` ≈ 256/512/512). Cooperative single-agent execution (no parallel agents in v1). Gate = LLM role that proposes within runtime-enforced caps.
