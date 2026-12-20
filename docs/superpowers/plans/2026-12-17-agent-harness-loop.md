# Agent harness, part 1: the loop - Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The device agent works an action request to the end - plan mode (re-plan the rest after a failed step) and step mode (one step per model call) - and stops only for a named reason, with no new authority.

**Architecture:** A pure leaf `src/kernel/agent_loop.rs` owns every decision (modes, budgets, stop rules, no-progress, confirmation, evidence, transcript, settings, trace); `cli.rs` glue calls the existing plan author (`console_plan_turn`) and the existing executor (`console_execute_plan_dag`) and asks the leaf what to do next.  The re-plan/step prompt text is data appended after the cached planner prefix; step mode is the plan grammar with a step cap of 1.

**Tech Stack:** Rust `no_std` kernel (`alloc`), host tests via `#[path]` mounts in `tests/kernel_unit_tests.rs`, QEMU harness scenario (Python) under `tools/qemu_harness/scenarios/`.

**Spec:** `docs/superpowers/specs/2026-12-17-agent-harness-design.md` (sections 1-5, 8, 9).  Parts 2 (evaluation) and 3 (outside driver) get their own plans after this lands; they consume `agent loop trace json` defined here.

## Global Constraints

- No new authority: every step through `console_authorize_delegated_command`, package policy (`console_render_plan_step_commands` -> `agent_registry::policy_check`), autonomy tier, `python::agent_origin_scope`.
- Budgets (defaults): plan mode 3 re-plan rounds; step mode 8 steps; 180 s wall clock; 512 bytes per observation (`CLI_TOOL_OBSERVATION_MAX_BYTES`).  Settable ranges: rounds 1..=6, steps 1..=16, seconds 10..=600.
- Mode setting `plan|step|auto|off`, default `auto` (= plan for a local or router-direct author, step for a remote author).  `off` = today's single plan turn, byte-for-byte unchanged path.
- Settings file `/etc/agentic/loop.conf`, kernel-only write, `end`-terminated; changes operator-only (agent origin refused), audited ConfigChange resource `agentic/loop`.
- Prompt text is data: `assets/agent/loop_replan.txt`, `assets/agent/loop_step.txt` (`include_str!`), NOT under `.agents/nexusai/` (no KV seed re-bake).
- Plan-mode round 1 behaves as today (no new hold).  A later round's step with tier above `advisory` not already seen by the operator holds, unless autonomy is Full; step mode's first changing step always holds.  ONE hold: the existing world-model hold (`state.world_pending`, typed `yes`).
- Never print or log the request text in trace/interaction rows; tool commands and stop labels only.
- New `agent` verbs go into `AGENT_SUBCOMMANDS` (`cli.rs:3033`).
- Comments follow the repo style: dated, say why.

## Review Focus

1. A remote author whose step-mode reply is a multi-step plan (grammar does not run remotely) - expect: only the first step runs, the rest dropped, no error.  Test in Task 4.
2. A re-plan that re-proposes steps that already passed - expect: they are not run again.  Test in Task 1 (`remaining_drops_ok_steps`).
3. Ctrl-C typed while a step (not a model call) is running - expect: the loop stops `cancelled` before the next model call.  Test in Task 7 (QEMU: Ctrl-C sent after `console: step 2/` -> `console: stopped: cancelled`).
4. `agent loop mode` typed by an agent-origin line - expect refusal, setting unchanged.  Test in Task 3 (QEMU `fault as-agent`).
5. A held loop whose operator answers anything but `yes` - expect: hold and loop both dropped, the line handled normally.  Test in Task 6.

---

### Task 1: Pure leaf - types, stop rules, no-progress, remaining

**Files:**
- Create: `src/kernel/agent_loop.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod agent_loop;` next to `agent_plan`)
- Test: `tests/kernel_unit_tests.rs` (new `#[path = "../src/kernel/agent_loop.rs"] mod agent_loop;` + `mod agent_loop_tests`)

**Interfaces:**
- Produces (all `pub`, in `kernel::agent_loop`):
  - `enum Mode { Plan, Step, Auto, Off }`; `fn resolve(mode: Mode, remote_author: bool) -> Mode` (Auto -> Step if remote else Plan; others unchanged).
  - `struct Budget { rounds: u8, steps: u8, wall_s: u16, obs_bytes: u16 }`, `const Budget::DEFAULT` = `{3, 8, 180, 512}`.
  - `enum Tier { Advisory, Staged, Full }` (mirror of `agent_manifest` tier; glue maps).
  - `enum Refusal { Tier, Policy, NeedsApproval, NotACommand, World }`.
  - `enum StepEnd { Ok, Failed, Unchecked, Refused(Refusal), Skipped }`.
  - `struct StepRecord { cmd: String, tier: Tier, end: StepEnd, excerpt: String, round: u8 }`.
  - `enum BudgetKind { Rounds, Steps, Wall }`; `enum Stop { Done, Answered, Budget(BudgetKind), NoProgress, Refused(Refusal), Cancelled, NeedsOperator, ModelError, NoPlan }`; `fn Stop::label(&self) -> &'static str` with exactly: `done answered budget-rounds budget-steps budget-wall no-progress refused-tier refused-policy refused-approval refused-command refused-world cancelled needs-operator model-error no-plan`.
  - `struct LoopState { request: String, mode: Mode, budget: Budget, round: u8, records: Vec<StepRecord>, seen: Vec<String>, elapsed_ms: u64 }`; `fn LoopState::new(request: &str, mode: Mode, budget: Budget) -> Self` (round 0); `fn steps_run(&self) -> u8` (records not `Skipped`).
  - `fn remaining(records: &[StepRecord], proposed: &[&str]) -> Vec<usize>` - indices of `proposed` to run: drops a command (exact string) that already ended `Ok`.
  - `fn after_round(st: &LoopState) -> Option<Stop>` - evaluated after each executed round, in this order: any record of `st.round` `Refused(r)` -> `Refused(r)`; plan mode and every record of `st.round` `Ok` -> `Done`; a command `Failed`/`Unchecked` in two different rounds -> `NoProgress`; plan mode `st.round > budget.rounds` (round 1 is the first plan, so 1 + rounds) -> `Budget(Rounds)`; `steps_run() >= budget.steps` -> `Budget(Steps)`; `elapsed_ms >= wall_s*1000` -> `Budget(Wall)`; else `None`.
  - `fn after_proposal(st: &LoopState, kept: usize, answered: bool) -> Option<Stop>` - `answered` -> `Answered` (step mode) / `Done` if plan mode and no failure in the last round else `Answered`; `kept == 0` and not answered -> `NoProgress`.

Note for the reviewer: the spec's "a re-plan whose remaining steps equal the previous ones stops" would stop the single retry the fail-once recovery needs; this plan uses "the same command failed in two rounds" plus "a re-plan that keeps nothing" instead, which is what the spec's other rule ("same step fails twice") already covers.

- [ ] **Step 1: Write the failing tests** in `agent_loop_tests`:
  - `resolve_auto_by_author`: `resolve(Auto,false)==Plan`, `resolve(Auto,true)==Step`, `resolve(Off,true)==Off`.
  - `stop_labels_exact`: every `Stop` variant's label equals the list above.
  - `plan_all_ok_is_done`: round 1, two `Ok` records -> `Some(Done)`.
  - `refusal_stops_at_once`: a `Refused(Policy)` record in the round beats a `Failed` one -> `Some(Refused(Policy))`.
  - `same_failure_twice_no_progress`: `"net status"` `Failed` in rounds 1 and 2 -> `Some(NoProgress)`; once only -> `None`.
  - `round_budget`: plan mode, budget.rounds=3, round 4 with a failure -> `Budget(Rounds)`; round 3 -> `None`.
  - `step_budget`: step mode, 8 non-skipped records -> `Budget(Steps)`.
  - `wall_budget`: `elapsed_ms = 180_000` -> `Budget(Wall)`.
  - `remaining_drops_ok_steps`: records `[Ok "a", Failed "b"]`, proposed `["a","b","c"]` -> `[1,2]`.
  - `replan_keeping_nothing_is_no_progress`: `after_proposal(st, 0, false) == Some(NoProgress)`.
- [ ] **Step 2: Run** `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --test kernel_unit_tests agent_loop_tests` - expect compile failure (module missing).
- [ ] **Step 3: Implement** the module (header comment: date, purpose, "pure leaf: no kernel imports, mounted by kernel_unit_tests").
- [ ] **Step 4: Run** the same command - expect all PASS.
- [ ] **Step 5: Commit** `agent loop: pure decision leaf (modes, budgets, stop rules)`.

### Task 2: Pure leaf - confirmation, evidence, transcript, fit, settings, trace

**Files:**
- Modify: `src/kernel/agent_loop.rs`
- Test: `tests/kernel_unit_tests.rs` (`agent_loop_tests`)

**Interfaces:**
- Consumes: Task 1 types.
- Produces:
  - `fn confirm_reasons(st: &mut LoopState, proposed: &[(&str, Tier)], full_tier: bool) -> Vec<String>` - plan mode round 1: push every command to `st.seen`, return empty.  Otherwise: one line `new changing step: <cmd>` per command with tier > Advisory not in `st.seen`; empty when `full_tier`.  Advisory commands are pushed to `seen` either way.
  - `fn mark_seen(st: &mut LoopState, cmds: &[&str])`.
  - `fn render_evidence(records: &[StepRecord], obs_bytes: usize, out: &mut String)` - one entry per record, in order: `ok <cmd>` / `failed <cmd>: <excerpt>` / `unchecked <cmd>: <excerpt>` / `refused <cmd>` / `not run <cmd>`; excerpts cut at `obs_bytes` on a char boundary with `...` appended when cut; newline-separated.
  - `fn render_transcript(records: &[StepRecord], obs_bytes: usize, compact: bool, out: &mut String)` - full: `step N: <cmd> -> <end-word>\n<excerpt>` per record; compact: all but the last two collapse to `step N: <cmd> -> <end-word>`.
  - `fn fits(prompt_tokens: usize, out_tokens: usize, context: usize) -> bool` = `prompt_tokens + out_tokens + 64 <= context`.
  - `struct Settings { mode: Mode, budget: Budget }`, `const Settings::DEFAULT` (Auto, Budget::DEFAULT); `fn parse_settings(text: &str) -> Option<Settings>` - lines `mode=<plan|step|auto|off>`, `rounds=N`, `steps=N`, `seconds=N`, final line `end`; unknown key, out-of-range value or missing `end` -> `None`; absent keys take defaults; `fn serialize_settings(s: &Settings) -> String`.
  - `fn set_budget(b: &mut Budget, key: &str, n: u32) -> Result<(), &'static str>` - keys `rounds|steps|seconds`, ranges from Global Constraints, error `"out of range"` / `"unknown budget"`.
  - `struct TraceEntry { mode: Mode, rounds: u8, records: Vec<StepRecord>, stop: Stop }`; `fn render_trace_lines(t: &TraceEntry, out: &mut String)` - `round R step N <cmd> <end-word>` per record then `stop <label>`; `fn render_trace_json(t: &TraceEntry, out: &mut String)` - one object `{"mode":"plan","rounds":2,"stop":"done","steps":[{"round":1,"cmd":"...","end":"failed"}]}` (JSON-escape `"` `\` and control chars as `\u00XX`; no excerpts, no request).
  - End words: `ok failed unchecked refused skipped`.

- [ ] **Step 1: Write the failing tests:**
  - `round1_plan_never_asks`: plan mode, round 1, `[("wifi connect x", Full)]` -> empty, and `seen` contains it.
  - `new_changing_step_asks`: round 2, seen `["net status"]`, proposed `[("net status",Advisory),("bus enable i2c3",Staged)]` -> `["new changing step: bus enable i2c3"]`; with `full_tier=true` -> empty.
  - `step_mode_first_change_asks`: step mode round 1, `[("rm /var/x", Staged)]` -> one reason.
  - `evidence_trims_on_char_boundary`: excerpt of 600 `é` bytes-worth, `obs_bytes=512` -> ends with `...`, `is_char_boundary` holds, length <= 515.
  - `transcript_compact_keeps_last_two`: 4 records, compact -> first two lines have no excerpt, last two do.
  - `settings_roundtrip`: serialize DEFAULT then parse == DEFAULT; text without `end` -> `None`; `rounds=7` -> `None`; `color=red` -> `None`.
  - `set_budget_ranges`: `seconds=5` -> Err, `steps=16` -> Ok.
  - `trace_json_has_no_request`: `LoopState::new("patient smith", ...)` -> trace json does not contain `smith`; contains `"stop":"done"`; a cmd with `"` is escaped.
- [ ] **Step 2: Run** `... --test kernel_unit_tests agent_loop_tests` - expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** - expect PASS.
- [ ] **Step 5: Commit** `agent loop: confirmation rule, evidence, transcript, settings, trace`.

### Task 3: Settings store and `agent loop` console verbs

**Files:**
- Create: `src/kernel/agent_loop_svc.rs` (glue: settings in a `spin::Mutex<Settings>`, load/save, trace ring of 4 `TraceEntry`)
- Modify: `src/kernel/mod.rs`; `src/kernel/cli.rs` (`AGENT_SUBCOMMANDS` add `b"loop"`; `agent loop` dispatch next to `agent world`); `src/kernel/fs_write_policy.rs` (`/etc/agentic/loop.conf` in the kernel-only list, following `startup.conf`); boot: call `agent_loop_svc::load()` where `startup_conf` is loaded.
- Test: `tools/qemu_harness/scenarios/agent_loop.py` (created here, extended in Task 7)

**Interfaces:**
- Consumes: Task 2 `Settings`, `parse_settings`, `serialize_settings`, `set_budget`, `TraceEntry`, `render_trace_*`.
- Produces: `pub const CONF_PATH: &str = "/etc/agentic/loop.conf"`; `pub fn load()`; `pub fn settings() -> Settings`; `pub fn set_mode(m: Mode) -> Result<(), &'static str>`; `pub fn set_budget_key(key: &str, n: u32) -> Result<(), &'static str>` (both save + audit `agentic/loop` ConfigChange); `pub fn push_trace(t: TraceEntry)`; `pub fn trace(n: usize) -> Option<TraceEntry>` (0 = last).
- Console: `agent loop status` prints `loop: mode=<m> rounds=<r> steps=<s> seconds=<w>` then `loop: last stop=<label> rounds=<r> steps=<n>` or `loop: no run yet`; `agent loop mode <m>`; `agent loop budget <key> <n>`; `agent loop trace [n] [json]`.  Agent origin on `mode`/`budget`: `agent: loop: denied: only the operator can change the loop` (+ `mark_command_failed`).  An unreadable/invalid file at boot: defaults + one status note `loop: settings file invalid, using defaults` (never fatal).

- [ ] **Step 1: Write the QEMU scenario** `agent_loop.py` (pattern: `agent_plan_run.py`) with commands `agent loop status`, `agent loop mode step`, `agent loop budget seconds 5`, `agent loop budget steps 9`, `fault as-agent agent loop mode off`, `agent loop status`, `agent loop trace` and assertions: `loop: mode=auto rounds=3 steps=8 seconds=180`, `loop: no run yet`, `agent: loop: budget: out of range`, `agent: loop: denied: only the operator can change the loop`, `loop: mode=step rounds=3 steps=9 seconds=180`.
- [ ] **Step 2: Add Makefile target** `test-agent-loop` (copy of `test-agent-plan-run` recipe, but `$(MAKE) build ... FAULT_FEATURE=fault-injection` with features `agentic-os,display-virtio-gpu`; log `$(STATE_DIR)/agent-loop-serial.log`; `## QEMU: agent loop modes, stop rules and holds without a model`).  Run `make test-agent-loop` - expect FAIL (verb unknown, re-planned as chat).
- [ ] **Step 3: Implement** `agent_loop_svc.rs` and the dispatch.
- [ ] **Step 4: Run** `make test-agent-loop` - expect PASS.  Then `cargo check --target aarch64-unknown-none --no-default-features` - expect clean.
- [ ] **Step 5: Commit** `agent loop: settings, status/mode/budget/trace verbs`.

### Task 4: Step cap in the plan grammar

**Files:**
- Modify: `src/kernel/plan_grammar.rs` (`PlanShape` gets `max_steps: u8`, 0 = `PLAN_MAX_STEPS`; after `max_steps` steps are opened only `]` may follow a step's `}`; builder `pub fn with_max_steps(mut self, n: usize) -> Self` beside `with_min_steps`, clamps 1..=`PLAN_MAX_STEPS`, and lowers `min_steps` to it)
- Modify: `src/kernel/agent_router.rs` (`pub fn set_plan_max_steps(n: usize)`, `pub fn plan_max_steps() -> usize`, same atomic pattern as `set_plan_min_steps`, 0 = no cap)
- Modify: `src/kernel/llm_engine.rs:21522` (chain `.with_max_steps(agent_router::plan_max_steps())` when non-zero)
- Modify: `src/kernel/agent_plan.rs`: `pub fn cap_steps(m: &mut DagManifest, n: usize)` - truncate to `n` and drop `needs` pointing past it (remote author: no grammar).
- Test: `tests/kernel_unit_tests.rs` (`plan_grammar_tests`, `agent_plan` tests)

- [ ] **Step 1: Write the failing tests:** `max_steps_one_closes_after_first` (feed a one-step plan prefix through the automaton with `with_max_steps(1)`; after the first step's `}` a `,` is refused and `]` accepted); `max_steps_lowers_min` (`with_min_steps(3).with_max_steps(1)` closes after 1); `cap_steps_truncates_and_drops_dangling_needs` (3 steps, step 1 needs 0 -> cap 1 -> 1 step, needs empty).
- [ ] **Step 2: Run** `... --test kernel_unit_tests plan_grammar_tests cap_steps` - expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** - expect PASS, and the whole `plan_grammar_tests` group still passes.
- [ ] **Step 5: Commit** `plan grammar: optional step cap (step mode)`.

### Task 5: Per-step outcomes from the executor + fail-once fault

**Files:**
- Modify: `src/kernel/cli.rs` - `execute_dag_manifest_via_console` (`ConsoleExec` gets `ends: Vec<agent_loop::StepEnd>` parallel to `excerpts`: authorization refusal -> `Refused(Tier)`, `command_failed` -> `Failed`, ran but `expect` missing -> `Unchecked`, success -> `Ok`; latest attempt wins; never-invoked -> `Skipped`); return type gains the `ends` vector (update its two callers).
- Modify: `src/kernel/cli.rs` - new `fn console_execute_plan_dag_records(manifest, prompt_str, uart, state, now, synthesize, extra_hold: &[String]) -> (agent_plan::PlanRun, Vec<agent_loop::StepRecord>)`; `console_execute_plan_dag` becomes a wrapper passing `&[]` and dropping the records.  Plan-level aborts map to one `Refused` record for the whole plan: `tools-denied`/`policy-denied` -> `Refused(Policy)`, needs-approval held -> `Refused(NeedsApproval)`, `world-refused` -> `Refused(World)`, unknown command -> `Refused(NotACommand)`; `awaiting-confirm` -> no record (the glue reads `PlanRun.aborted == Some("awaiting-confirm")`).  Records carry `tier` from the tool manifest (`agent_registry` lookup of the step's first word; unknown -> `Full`, the safe side).
- `extra_hold`: when non-empty, print each line as `world: hold: <line>` and hold exactly like `PreRunVerdict::Confirm` (same `WorldPendingPlan`), even when the world model says `Skip`/`Run`.
- Modify: `src/kernel/cli.rs` fault verbs (`subcmd == b"inject"`, `cli.rs:57786`): `fault inject loop-step-fail-once <tool>` (feature `fault-injection`): the next step whose first word is `<tool>` ends `Failed` without running; `fault inject loop-step-fail-always <tool>`: every such step fails; `fault inject loop-step-ok` clears both.
- Test: `tools/qemu_harness/scenarios/agent_loop.py`

- [ ] **Step 1: Extend the scenario:** `agent loop mode off`, `agent autonomy staged`, `fault inject loop-step-fail-once storage_status`, a request the router plans as `storage_status` + `agent_status` (use corpus wording from `assets/plan_bench.conf` that `agent plan bench` shows as router-planned), assert the checklist marks `storage status` failed and `agent status` ok, and `loop:` lines do NOT appear (mode off = old path).
- [ ] **Step 2: Run** `make test-agent-loop` - expect FAIL (`fault inject loop-step-fail-once` unknown).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `make test-agent-loop` and `make test-agent-plan-run` - expect both PASS (old path unchanged).
- [ ] **Step 5: Commit** `agent plan executor: per-step outcomes for the loop; fail-once fault`.

### Task 6: The loop turn (plan mode + step mode) and the resumable hold

**Files:**
- Create: `assets/agent/loop_replan.txt`, `assets/agent/loop_step.txt` (placeholders `{{evidence}}` / `{{transcript}}`, rendered with `plan_template::render`; replan text: the earlier steps and their results are below, plan ONLY what is still needed, do not repeat steps marked ok, answer with ANSWER if nothing is left; step text: choose the ONE next step, or ANSWER when the request is done)
- Modify: `src/kernel/cli.rs`:
  - `PlanTurnTrace` gains `loop_suffix: Option<String>` and `step_cap: u8`, both preserved across the reset at the top of `console_plan_attempt` (like `show_prompt`); `console_plan_attempt` appends `loop_suffix` after the built prompt (after the Request line, so the cached prefix is untouched) and, for a local author, calls `agent_router::set_plan_max_steps(step_cap)` around the infer (reset to 0 after, also on error - a drop guard like `ClearRouteOnDrop`); for a remote author, `agent_plan::cap_steps` after parse.
  - `fn console_loop_turn(request: &str, uart, state, now) -> agent_loop::Stop` - `resolve(settings().mode, remote author active)`; round loop: before each model call `drain_busy_console_input` (Err(Cancelled) -> `Cancelled`) and wall clock; author via `console_plan_turn` with the trace's suffix (round 1 plan mode: no suffix; later rounds: `loop_replan` with `render_evidence`; step mode: `loop_step` with `render_transcript`, `compact` when `!fits(est_tokens(prompt), CONSOLE_PLAN_LOCAL_MAX_TOKENS, context)`, `step_cap=1`); `PlanTurn::Answer` -> `after_proposal(.., answered=true)`; `Unavailable`/`InferError` -> `ModelError` (`Cancelled` -> `Cancelled`); `NoRoute`/`Malformed` in round 1 -> `NoPlan`, later -> `NoProgress`; `Plan` -> `remaining` filter, `after_proposal(kept)`, `confirm_reasons` -> `console_execute_plan_dag_records(..., synthesize=false, extra_hold)`; `aborted == Some("awaiting-confirm")` -> park `LoopState` and stop `NeedsOperator`; append records; `after_round`.  After the loop: one summary (existing synthesis call, all records' excerpts) unless the stop is `Cancelled`/`NeedsOperator`; print `console: stopped: <label>` (kernel text, never model text) unless `Done`/`Answered`; `push_trace`; `note_agent_action(now, "agent-loop", stop is Done|Answered, stop.label())`.
  - Each re-plan prints `console: re-planning (round R/N): <first failed cmd> <end-word>`; each step-mode step `console: step N/M`.
  - `WorldPendingPlan` gains `loop_state: Option<agent_loop::LoopState>`; the `yes` handler (`cli.rs:72623`) after running the held plan: if `loop_state` is `Some`, `mark_seen` the held commands, append the run's records and continue `console_loop_turn`'s round loop from that state (factor the round loop into `fn console_loop_rounds(st: LoopState, ...) -> Stop`).  Any other line: drop both (existing `world: held plan cancelled` message).
  - Hook: in `console_try_plan_dag`, when `resolve(settings().mode, ..) != Off`, call `console_loop_turn` instead of `console_plan_turn` + execute; `Off` keeps the current code path untouched.
  - Step mode with no model and `agent_plan_direct()`: the direct plan's first step not yet run is the proposal (that is the router-only author; it makes step mode testable without a model).
- Test: `tools/qemu_harness/scenarios/agent_loop.py`

- [ ] **Step 1: Extend the scenario** (no model; `agent plan direct on` as in `agent_plan_run.py`):
  - plan mode recovery: `agent loop mode plan`, `fault inject loop-step-fail-once storage_status`, the two-tool request -> assert `console: re-planning (round 2/4): storage status failed`, storage step ok in round 2, `agent status` NOT run twice (count its checklist row once), `agent loop trace` shows `stop done`.
  - no progress: `fault inject loop-step-fail-always storage_status`, same request -> `console: stopped: no-progress` after round 2; then `fault inject loop-step-ok`.
  - policy/tier refusal: `agent autonomy advisory` + a request whose step needs `staged` -> `console: stopped: refused-tier`, exactly one round.
  - step mode: `agent loop mode step`, the two-tool request -> `console: step 1/8`, `console: step 2/8`, `stop answered` or `stop done` per the direct author's end (assert the trace has two `ok` steps).
  - hold + resume: `agent autonomy staged`, step mode, a request routed to a `staged` tool -> `world: hold: new changing step: <cmd>`; type `yes` -> the step runs and `agent loop trace` shows it; repeat and type `no` -> `world: held plan cancelled`, trace shows `stop needs-operator`.
  - `fault as-agent yes` on a hold -> `world: denied: only the operator can confirm a held plan`.
- [ ] **Step 2: Run** `make test-agent-loop` - expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `make test-agent-loop`, `make test-agent-plan-run`, `make test-agent-route`, `make test-package-deploy` - expect all PASS.  `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness` - clean.
- [ ] **Step 5: Commit** `agent loop: plan and step modes, resumable hold`.

### Task 7: Docs, compliance rows, final gates

**Files:**
- Create: `docs/development/agent-harness.md` (part 1 section: modes, budgets, stop labels table, hold rule, `agent loop` verbs, how to test; parts 2/3 marked "planned")
- Modify: `AGENTS.md` (one entry under "Agent control plane", repo style: date, files, verbs, tests, "QEMU-tested, board-untested, real-model behaviour unmeasured")
- Modify: `docs/compliance/UCF.md` source data per its schema (agent-autonomy control note; risk "re-plan adds an unseen changing step" mitigated by the hold) then `python3 tools/compliance/ucf_export.py --emit` and `--check`
- Modify: `tools/qemu_harness/scenarios/agent_loop.py` (Ctrl-C: in step mode with budget steps 16, send Ctrl-C after `console: step 2/` -> assert `console: stopped: cancelled`)

- [ ] **Step 1: Add the Ctrl-C case**; run `make test-agent-loop` - expect PASS.
- [ ] **Step 2: Write the docs and UCF rows**; run `python3 tools/compliance/ucf_export.py --check` - expect clean.
- [ ] **Step 3: Full gates:** `cargo fmt --check`; `cargo test --locked --target <host> --tests`; `cargo clippy --target <host> --tests -- -D clippy::correctness`; `make test-agent-loop test-agent-plan-run test-agent-route test-package-deploy` - expect all PASS (note the four known pre-existing planner-prompt failures on main if they still occur; they are not this change).
- [ ] **Step 4: Commit** `agent loop: guide, AGENTS.md entry, UCF rows`.
- [ ] **Step 5: Real-model check (Mac, not CI):** boot the 5B-equivalent QEMU/HVF image with the real packs (`tools/coder_slot_check.sh` pattern), run the bench's first ten requests with `agent loop mode plan` and `step`; record the numbers in the guide as "QEMU/HVF, not board".  No commit gate - report results to the owner.
