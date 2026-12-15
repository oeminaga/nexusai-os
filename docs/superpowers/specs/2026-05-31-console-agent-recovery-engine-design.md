# Console Agent — Unified Interactive Recovery Engine

**Status:** Draft for review
**Date:** 2026-05-31
**Author:** Okyaz Eminaga (with Claude)
**Area:** `src/kernel/cli.rs` (console agent), `src/kernel/python.rs`, `src/kernel/memory_agent.rs`
**Related specs:** `2026-05-31-memory-agent-design.md` (owns the `.noinit` FaultRecord ring this engine's kernel-fault adapter consumes), `2026-05-07-agent-os-tool-builder-design.md`

---

## 1. Problem

The NexusAI console agent (the `write a script that…` flow) is fire-and-forget. It evaluates a request, synthesizes an artifact (Python GUI script, shell script, or a system operation), runs it, and prints `phase -> close [success|error]` — then stops. Three gaps:

1. **No clarification.** Even when a request is underspecified ("write a script that manages gui text inputs and print them"), it goes straight to deterministic synthesis with no questions.
2. **GUI appears to exit.** The agent rewrites a generated GUI app's `app.run()` → `app.run_background()` (`rewrite_generated_gui_for_background`, cli.rs:11841). `run_background()` returns immediately and background polling is intentionally left **off** (enabling it on the same tick as the exec caused a historical crash, cli.rs:12047). The window is "alive" but never stepped, so it looks like it exited.
3. **No recovery.** When an artifact fails — Python exception, bad GUI structure, non-runnable script, a failed shell script, a failed system op, an OS runtime error, or a kernel fault — the agent does not diagnose, fix, and re-run. The user is left to start over.

The user wants the agent to become an **interactive problem-solving helper**: ask up front when needed, keep the GUI alive, and — across **all error sources, not just Python** — notice failures, fix simple ones deterministically, escalate complex ones to the LLM, and involve the user dynamically.

## 2. Goals

- **G1 — Ask up front (when underspecified).** Before generating, ask focused clarifying question(s) only when the request is ambiguous; keep today's fast path for clear requests.
- **G2 — Keep the GUI alive.** A launched agent GUI app stays interactive instead of appearing to exit.
- **G3 — Unified recovery engine.** One **error-source-agnostic** loop that handles failures from: Python scripts, shell/system scripts, system-tool ops, OS runtime/boot errors, and kernel faults.
- **G4 — Complexity-tiered, dynamic autonomy.** Simple/known errors → deterministic auto-fix (silent, bounded). Complex/unknown → remote-LLM diagnosis → preview → ask. Retry budget and when-to-ask are **dynamic** (a function of source, error class, and confidence), not a fixed constant.
- **G5 — Graceful degradation.** When a complex error needs the LLM but no remote endpoint is configured, state plainly that it needs `/etc/agentic/llm-remote.conf` and stop (do not silently loop).

## 3. Non-goals

- In-process catching of kernel traps. A kernel fault halts the OS; the engine can only help **after reboot** by reading the persisted FaultRecord (cross-reboot model). In-process trap recovery is explicitly out of scope.
- Replacing the existing phase state machine or the deterministic templates. The engine wraps and reuses them.
- A persistent free-form conversational agent (Approach C). Rejected as too large and regression-prone against existing deterministic templates/tests.
- New globals or heap structures outside `CliState` for the in-session path. All in-session engine state lives in the existing `CliState.guided_agent` `Copy` struct.

## 4. Background — existing machinery to reuse

| Concern | Existing code |
|---|---|
| Guided interactive Q&A | `ask_guided_question`, `start_guided_workflow`, `handle_guided_agent_reply`, `guided_cancel_request`/`guided_back_request` (cli.rs:8514, 8530, 9610); state in `AgentGuidedWorkflow` / `GuidedToolKind` (cli.rs:975, 993) |
| Reply dispatch entry | `handle_guided_agent_reply` called from the prompt handler (cli.rs:14505) |
| Request → task | `console_generated_task_request` → `ConsoleGeneratedTask` (Plan/LlmSynthesize/Error) (cli.rs:1408, 14717) |
| Generate + static review + run + retry | `execute_generated_python_actions_with_retry` (cli.rs:12562), `execute_generated_python_actions` (cli.rs:11876), `review_generated_python_body`, `gui_generated_script_is_compatible` (cli.rs:10798) |
| Async GUI launch | `queue_pending_generated_gui_launch` / `take_pending_generated_gui_launch` (cli.rs:1670, 30363); `run_generated_gui_background` (cli.rs:12014); `rewrite_generated_gui_for_background` (cli.rs:11841) |
| Failure signal | `kernel::python::last_script_failed()` / `clear_last_script_status()`, `PY_LAST_SCRIPT_FAILED`; `rc` from `execute_script` |
| Background GUI stepping | `set_background_gui_polling_allowed`, `enable_background_gui_polling`, `poll_background_gui` (python.rs:9246, 9270) |
| LLM availability + tiering | `agent_prefers_llm_synthesis()` (cli.rs:170), `agent_script_source()` / `AgentScriptSource` (cli.rs:141), `kernel::llm_remote::is_configured_cached()`, `nexusai_llm_is_remote_active()` (python.rs:7759) |
| Remote-required pattern | cli.rs:15153 already prints "remote llm is required … configure /etc/agentic/llm-remote.conf" |
| Kernel-fault capture | `kernel::memory_agent` FaultRecord ring (14×512 B `.noinit` slots), `CURRENT_ACTIVITY` breadcrumb, `FLAG_CONSUMED` (memory_agent.rs) — owned by the memory-agent spec |

## 5. Architecture

### 5.1 The engine spine (source-agnostic, built once)

A single state machine drives every recovery, regardless of where the error came from. Sources are normalized into one event type:

```
RecoveryEvent {
    source:   RecoverySource,   // PythonScript | ShellScript | SystemOp | OsRuntime | KernelFault
    timing:   RecoveryTiming,   // InSessionSync | InSessionAsync | PostReboot
    summary:  bounded-text,     // human-readable one-liner ("SyntaxError line 4", "firewall add failed: …")
    detail:   bounded-text,     // fuller error text fed to the LLM on escalation
    artifact: ArtifactRef,      // None | GeneratedScriptPath | SystemCommand | FaultRecordSeq
    class:    ErrorClass,       // classifier output (see 5.4)
    attempt:  u8,
}
```

State machine:

```
            ┌─────────────┐
            │ Classifying │  (pure: detail+source → ErrorClass + confidence)
            └──────┬──────┘
                   │
       ┌───────────┴────────────┐
       │ simple & confident      │ complex / low-confidence
       ▼                         ▼
  ┌──────────┐            ┌─────────────┐   no remote?  ┌──────────────────┐
  │AutoFixing│──fail/N──▶ │  Diagnosing │──────────────▶│ NeedRemote (stop)│
  │  (n<budget)           │   (LLM)     │               └──────────────────┘
  └────┬─────┘            └──────┬──────┘
       │ fix ready               │ fix ready (preview)
       ▼                         ▼
  ┌─────────┐  ask?  ┌──────────────┐  retry/edit/cancel
  │ReRunning│◀───────│ AwaitingUser │◀────────── user reply
  └────┬────┘        └──────────────┘
       │ ok                ▲
       ▼                   │ still failing & budget left
  ┌─────────┐              │
  │ Resolved│              └── back to Classifying with new attempt
  └─────────┘   budget exhausted ─▶ GaveUp (report + stop)
```

- **Dynamic budget (G4):** `retry_budget(source, class, confidence)` returns a small per-episode cap and a "when to ask" point. e.g. high-confidence Python `SyntaxError` → up to 2 silent deterministic auto-fixes; complex unknown runtime error → 0 silent, ask after first diagnosis; a system-op permission failure → ask immediately (no silent retry of privileged ops).
- **Always interruptible:** `AwaitingUser` reuses `guided_cancel_request`/`guided_back_request`; free-text is folded into the next regeneration as feedback (same mechanism as the existing `_with_retry` feedback strings).

### 5.2 In-session integration (`CliState.guided_agent`)

Add `GuidedToolKind::Recovery` and a small embedded record in `AgentGuidedWorkflow` (all `Copy`, fixed-size buffers — matching the existing firewall/schedule fields):

```
recovery_source:  u8,
recovery_phase:   u8,   // Classifying/AutoFixing/Diagnosing/AwaitingUser/ReRunning
recovery_attempt: u8,
recovery_budget:  u8,
recovery_class:   u8,
task_desc:        [u8; CLI_GUIDED_TASKDESC_MAX],  task_desc_len: usize,
artifact_path:    reuse existing dest[] or a new bounded buffer,
```

Replies route through the existing `handle_guided_agent_reply` (cli.rs:9610) → new `handle_guided_recovery_reply`, which interprets `retry` / free-text-change / `cancel` and advances the state machine.

### 5.3 Adapters (one per source; each ~self-contained)

| Adapter | Trigger point | How it re-runs | Timing |
|---|---|---|---|
| **PythonScript** | (a) sync: `execute_generated_python_actions_with_retry` returns a failure; (b) async: in `cli::poll()` after the queued `execute_script` returns, read `last_script_failed()` (cli.rs:30379) | re-`execute_generated_python_actions_with_retry` with corrected body | InSessionSync + InSessionAsync |
| **ShellScript** | `script run <path>` generated-task failure (rc≠0) | re-run the regenerated script | InSessionSync |
| **SystemOp** | a guided system operation fails (firewall/schedule/net/storage/monitoring/medical) — non-zero result from the op | re-issue the corrected command | InSessionSync |
| **OsRuntime** | boot/runtime notices (net/dhcp/driver/storage/service health) surfaced via the existing notice channel | propose remediation command; re-check | InSessionAsync |
| **KernelFault** | on next boot, an unconsumed `FaultRecord` in the `.noinit` ring (`!FLAG_CONSUMED`) | cannot re-run; **diagnose only** — summarize the trap (FAR/ELR/activity breadcrumb), offer guidance, mark `FLAG_CONSUMED` | PostReboot |

Each adapter implements two operations: `to_event(raw) -> RecoveryEvent` and `rerun(corrected) -> Outcome` (KernelFault's `rerun` is a no-op — diagnose-only).

### 5.4 Error classification & tiering (G4)

`classify(source, detail) -> (ErrorClass, confidence)`:
- **Deterministic-fixable (high confidence):** known classes with known remedies — GUI structure lint failures (`gui_generated_script_is_compatible` reasons), missing `app.add`, non-runnable script, the existing `review_generated_python_body` reasons, common `SyntaxError`/`NameError`/`IndentationError` shapes (the existing retry prompt at cli.rs:12810 already enumerates these).
- **Complex/unknown (low confidence):** runtime exceptions with no known remedy, system-op failures whose cause isn't a known precondition, OS-runtime faults needing judgment.
- Deterministic tier reuses the deterministic templates + `_with_retry`. Complex tier escalates to the LLM via the same synthesis path used by `agent_prefers_llm_synthesis()`, feeding `summary`+`detail`+artifact as the failure context (mirrors the existing failure-details prompt, cli.rs:12810).
- **G5:** if complex tier is reached and `kernel::llm_remote::is_configured_cached()` is false (and priority disallows/lacks local), emit the existing "remote llm is required … /etc/agentic/llm-remote.conf" message (cli.rs:15153) and transition to `GaveUp`.

### 5.5 Ask up front (G1)

New predicate `gui_script_request_is_underspecified(task_desc)`. Clear requests (e.g. `is_deterministic_gui_input_print_request`) skip questions (today's fast path preserved). Underspecified → set `GuidedToolKind::Recovery` in an "Asking" sub-phase (or a sibling `start_guided_script_helper`), ask 1 focused question via `ask_guided_question`, fold the answer into `task_desc`, then generate.

### 5.6 Keep the GUI alive (G2)

Root cause: `run_background()` returns immediately and bg polling stays off. Fix: after a **successful** queued launch, set a `pending_enable_bg_gui_after_launch` flag in `CliState`; `cli::poll()` consumes it **one tick after** `take_pending_generated_gui_launch()` succeeds (NOT the same tick — respecting the documented crash workaround at cli.rs:12047) and calls `enable_background_gui_polling()`. Thereafter `poll_background_gui` steps the app each tick so it stays interactive. This is the **highest-risk** element (it touches the bg-poll machinery implicated in the historical EC=0x25 crash); see Risks.

## 6. Data flow (Python GUI happy-then-fail example)

1. User: "write a script that manages gui text inputs and print them."
2. `gui_script_request_is_underspecified` → ambiguous → ask 1 question; answer folded into `task_desc`.
3. Synthesize (deterministic or LLM per `agent_prefers_llm_synthesis`), static review, queue launch, print progress.
4. Next `cli::poll()` ticks: queued `execute_script` runs; engine reads `last_script_failed()`.
   - **Success:** one tick later, enable bg polling (G2) → app stays alive. `Resolved`.
   - **Failure:** build `RecoveryEvent{PythonScript, …}` → `Classifying`.
5. Simple class → `AutoFixing` (≤budget) via `_with_retry`. Complex → `Diagnosing` (LLM) → preview → `AwaitingUser`.
6. User `retry` / describes a change / `cancel`. Loop until `Resolved` or budget → `GaveUp`.

## 7. Testing

- **Host unit tests** (`tests/kernel_unit_tests.rs`, reimplement-locally pattern): `gui_script_request_is_underspecified`, `classify`, `retry_budget` (dynamic), the state-machine transition function (pure: `(state, event) -> state'`), and `RecoveryEvent` construction per adapter. No MicroPython needed.
- **Adapter seams** are small pure functions (`to_event`, classify) tested in isolation.
- **Manual E2E** on `make run-hvf`: (a) underspecified request → question asked; (b) deliberately-broken Python request → deterministic auto-fix then LLM escalation then ask; (c) successful GUI request → window stays interactive; (d) failed `script run`; (e) reboot after a kernel fault → post-reboot diagnosis printed and record consumed.

## 8. Risks & mitigations

- **R1 — Keep-GUI-alive reintroduces the EC=0x25 crash.** The bg-poll machinery is implicated in the historical crash; that's why it's currently disabled. *Mitigation:* enable strictly one tick **after** the launch (never same-tick), behind a flag; gate behind a runtime toggle so it can be disabled fast; keep `gui poll-background on/off` manual control intact. If unstable, G2 ships disabled-by-default.
- **R2 — Engine scope creep.** Five sources is a lot. *Mitigation:* spine + adapters; adapters are independent and can be implemented/landed incrementally even though this one spec describes them all (see §10).
- **R3 — LLM recovery loops / cost.** *Mitigation:* dynamic budget is a hard per-episode cap; `GaveUp` always terminates back at the prompt; complex-without-remote stops immediately (G5).
- **R4 — `CliState` size growth.** `AgentGuidedWorkflow` is `Copy`; adding buffers grows every copy. *Mitigation:* reuse existing `dest[]`/bounded buffers where possible; cap `task_desc` length.
- **R5 — KernelFault adapter coupling.** Depends on the memory-agent FaultRecord ring. *Mitigation:* consume the ring's public API only (`FLAG_CONSUMED`, record fields); do not redefine it; this adapter lands after the ring is stable.

## 9. Open questions

- Exact `CLI_GUIDED_TASKDESC_MAX` and per-episode budget numbers (tune during implementation).
- Whether OsRuntime remediation should ever auto-apply (privileged) or always ask. Default: always ask for privileged remediation.

## 10. Implementation phasing (within this one spec)

Although specified together, implementation lands in dependency order so each step is reviewable and the engine is proven early:

- **P1 — Engine spine + PythonScript adapter + G1 (ask up front) + G2 (keep GUI alive).** Delivers the user's concrete case end-to-end.
- **P2 — ShellScript + SystemOp adapters.**
- **P3 — OsRuntime adapter.**
- **P4 — KernelFault adapter** (after the memory-agent FaultRecord ring is stable).

Each phase is a separate implementation plan produced via the writing-plans skill.
