# Agent harness: loop, evaluation, outside driver

Date: 2026-12-17. Owner request: "add agent harness approach" - all three
parts, both loop modes, design and build choices delegated ("design and the
best effective way").

## 1. Intent

The device agent answers an action request with ONE plan turn today: the
planner writes at most 6 steps, `taskgraph` runs them through the autonomy
gate, each step is checked by its `expect` substring, and a short second
inference summarises.  A failed step ends the turn; no output ever goes back
to the model.  The tool-call ReAct loop (`console_try_handle_tool_call_react`,
`cli.rs` section 10) does feed output back, but only to a REMOTE model, at
most 3 deep, outside the router/grammar/policy machinery the plan turn has.

The harness makes the agent work a task to the end: act, read what came
back, decide again, recover from a failed step, and stop for a stated
reason.  Then it measures that (evaluation), and lets an outside agent use
the device agent without becoming an operator (outside driver).

Three parts, built in this order (each depends on the one before):

1. **Loop** on the device, two modes: plan mode (A) and step mode (B).
2. **Evaluation**: score whole runs of the loop, not single plans.
3. **Outside driver**: a host bridge (MCP server over `nxdev`/SSH) through
   which an external agent asks the device agent, under agent origin
   enforced by the device.

## 2. Goals, non-goals, anti-goals

Goals

- A failed or unchecked step leads to a corrected attempt, bounded.
- Step mode works with the LOCAL model too, not only a remote one.
- Every stop has a named reason the operator and the bench can read.
- Same authority as today: every step through
  `console_authorize_delegated_command`, package policy
  (`agent_registry::policy_check`), autonomy tier, agent-origin scope.
- Cheap on the board: reuse the cached planner prefix (KV seed, `kvmemo`
  prefix store); the 3072-token context holds every turn.

Non-goals

- No new tools, no new authority, no parallel agents (the `agent_runtime`
  multi-agent skeleton stays as it is).
- No unattended background loop: a loop runs inside one operator line.
- No change to the 6-step plan cap or to plan grammar rules for plan mode.

Anti-goals (failure even if it "works")

- The loop retrying AROUND a policy refusal or a `needs-approval` refusal.
- A re-plan quietly adding a state-changing step the operator never saw.
- An outside agent reaching operator-only verbs because it logged in over
  SSH (a signed-in SSH session is an operator today).
- Prompt text as Rust literals (prompts are data, AGENTS.md).
- A change that stales the shipped KV seed without saying so.

## 3. Constraints that shape the design

- Context: board images run `context_tokens=3072`; the routed plan prompt
  is up to ~1900 tokens, plan output budget 1024
  (`CONSOLE_PLAN_LOCAL_MAX_TOKENS`).  A loop turn must fit the same window.
- Speed (board, 2026-12-16): batched prefill ~280 tok/s, decode ~19 tok/s
  on the 1.5B.  A re-plan of ~300 new prompt tokens + ~150 output tokens
  is ~1 s + ~8 s.  Prefill dominates only when the prefix is NOT reused.
- `kvmemo` (`kv_prefix_store.rs`) reuses chain-hashed 64-token blocks of a
  prompt prefix.  An APPEND-ONLY transcript therefore pays prefill only for
  what is new each round; rewriting earlier text (compaction) pays it again.
- The executor already keeps a sanitised excerpt of each step's output
  (`ConsoleExec::excerpts` in `execute_dag_manifest_via_console`) and the
  full capture (`outputs`).  Authorization refusal and command failure both
  surface as `Err(())` today - the loop must tell them apart.
- Prompts under `.agents/nexusai/` are part of the KV seed digest; text
  outside it (`assets/agent/...`, like `playbook_author.txt`) is not.

## 4. Approaches considered

| | Plan mode (A): plan, run, look, re-plan | Step mode (B): one step per model call |
|---|---|---|
| How | Today's plan turn; on a failed/unchecked step, a re-plan of the REST with the evidence | Model picks one tool, sees its output, picks the next, or answers |
| Reuses | Planner, router, plan grammar, KV seed, 6-step cap, bench | Router + grammar with a 1-step cap |
| Cost | 1 model call when nothing fails; +1 per recovery | 1 model call per step; append-only transcript keeps prefill small |
| Strength | Small models plan well from a fixed prompt (bench 8-10/10) | Branches on what it reads; fits open-ended diagnosis |
| Weakness | Cannot branch on an output that did not fail | Small models degrade as the transcript grows |

Owner decision: **both**.  Default selection (my call): `auto` = plan mode
for a local author, step mode for a remote one.  A third approach - a
free-form remote-only ReAct like today's - is dropped: it bypasses the
router, grammar and package policy, and step mode replaces it.

## 5. Part 1 - the loop

### 5.1 Shape

```text
request -> route -> mode?
  plan:  author plan -> run -> all ok? -> summary, stop(done)
                         \-> failed/unchecked -> evidence -> re-plan REST (round r+1)
  step:  transcript -> author ONE step or ANSWER -> run -> append observation -> repeat
every round: stop rules checked before the next model call
```

### 5.2 Pure leaf `src/kernel/agent_loop.rs`

No kernel imports (only `alloc`/`core`), mounted by `tests/kernel_unit_tests.rs`.
It owns every decision; `cli.rs` only calls models and the executor.

- `Mode { Plan, Step, Auto }`, `Budget { rounds, steps, wall_ms,
  obs_bytes }`.  Defaults: plan mode 3 re-plans; step mode 8 steps; both
  180 s wall clock; 512 bytes per observation (same as
  `CLI_TOOL_OBSERVATION_MAX_BYTES`).
- `StepRecord { cmd, tool, tier, outcome, excerpt, round }` with
  `StepEnd { Ok, Failed, Unchecked (ran, expect missing), Refused(Reason) }`
  and `Reason { Tier, Policy, NeedsApproval, NotACommand }`.
- `Stop { Done, Answered, Budget(which), NoProgress, Refused(Reason),
  Cancelled, NeedsOperator, ModelError }` - the ONLY ways a loop ends.
- `decide(&LoopState) -> Next { Author, Run(step), Confirm(steps), Stop(Stop) }`.
- Stop rules:
  - `Refused(Policy|Tier|NeedsApproval)` stops at once; never re-planned
    around.  `NeedsApproval` keeps today's held question (`HeldAsk`,
    typed `y` = one approval + re-run) - the loop ends, the held question
    re-enters it.
  - No progress: the same `(tool, args)` failing twice, or a re-plan whose
    remaining steps equal the previous remaining steps, stops `NoProgress`.
  - Budget: rounds, steps, or wall clock.
  - Ctrl-C (`EngineErrorCode::Cancelled` or the step-run cancel) =
    `Cancelled`.
- Confirmation rule (owner handed this over; my call): a re-plan or step
  that would run a tool with tier above `advisory` which was NOT in the
  plan the operator already saw is held for the operator, unless the
  autonomy tier is Full.  Read-only (`advisory`) steps never ask.  Step
  mode's first changing step always asks (the operator saw no plan).
  Agent-origin lines never answer it (same rule as every held question).
- ONE hold, not two (builder check; my call): the loop's hold IS the
  existing world-model hold (`world_state::pre_run` ->
  `PreRunVerdict::Confirm`, `state.world_pending`, typed `yes`).  The
  loop adds its trigger (new changing step) to the reasons that hold;
  a round that would trip either shows one combined hold with every
  reason, answered by the same typed `yes`.  On a hold the loop ends
  `NeedsOperator` and its state (`LoopState`: request, mode, rounds,
  step records, remaining budget) is parked in `CliState` next to
  `world_pending`; `yes` runs the held plan/step AND resumes the loop
  from that state; any other line drops both.
- Evidence for the model: per failed/unchecked step, `cmd`, outcome and
  the excerpt trimmed to the budget; ok steps as one line `ok <cmd>`.
- Step-mode transcript: append-only.  Compaction happens ONCE, only when
  the next round would not fit (`prompt + out budget > context - 64`):
  earlier observations collapse to one line each, the last two stay whole.
  (Append-only keeps `kvmemo` reuse; compaction pays one re-prefill.)

### 5.3 Glue in `cli.rs`

- New `console_loop_turn(request, ...)` called where the plan turn is
  called today for action requests (`console_try_plan_dag`); with the loop
  `off` the old path runs unchanged.
- Plan mode: `console_plan_attempt` for round 1 unchanged; re-plan rounds
  build the prompt = routed plan prompt (cached prefix) + `loop.replan`
  suffix holding the evidence; the plan grammar unchanged.  Ok steps are
  not re-run: the re-plan covers the rest only.
- Step mode: same routed prompt + `loop.step` suffix + transcript; the plan
  grammar with `PlanShape` step cap 1 (`plan_grammar` already clamps
  `min_steps`; add a max of 1) and `ANSWER` allowed.  A 1-step manifest
  goes through the same `tg::plan` / executor as a plan.
- `ConsoleExec::run` reports WHY it failed (authorization refusal vs
  command failure vs expect missing) through a side channel the loop reads;
  `tg::StepExecutor` keeps its signature.
- Summary: one final summary inference after the loop ends (not per round),
  fed every step's line; the stop reason is printed by the kernel, never
  left to the model.
- The KV seed: the new prompt text goes AFTER the cached planner prefix and
  lives in `assets/agent/loop_replan.txt` / `assets/agent/loop_step.txt`
  (outside `.agents/nexusai/`, like `playbook_author.txt`), so no seed
  re-bake.  (Planner policy text in `.agents/nexusai/prompts/` stays as is.)

### 5.4 Operator surface

- `agent loop status` - mode, budgets, last run: rounds, steps, stop.
- `agent loop mode plan|step|auto|off`, `agent loop budget
  rounds|steps|seconds <n>` - operator only (agent origin refused), saved
  in kernel-only `/etc/agentic/loop.conf` (`end`-terminated), audited
  `agentic/loop`.  Default `auto`.  `off` = today's single plan turn.
- `agent loop trace [n]` - the last run as one line per round (round,
  mode, step, outcome, stop) - also the machine-readable form part 2 reads
  (`trace json`).
- All new verbs in `AGENT_SUBCOMMANDS` (or the console re-plans them as
  chat).
- Each round: `note_agent_action("agent-loop", ...)` + interaction-log rows
  under the operator's request number (`step_verb` of the step's first
  word; never output text).  A new `AuditAction` is NOT needed - config
  changes use ConfigChange `agentic/loop`.
- Console view: the existing checklist rows; a re-plan prints
  `console: re-planning (round 2/3): <reason>`; a stop prints
  `console: stopped: <reason>`.

### 5.5 Replaces

`console_try_handle_tool_call_react` stays for a remote chat reply that
contains a tool call but is not an action request; when the loop is on,
action requests never reach it.  Removing it is a later cleanup, not this
work.

## 6. Part 2 - evaluation

- Corpus: extend `plan_bench_corpus.rs` lines with an optional end-state
  check `check=<console command> expect=<substring>` and an optional
  `fault=<fault inject verb>` armed before the run (to force a recovery:
  e.g. a step that fails once).  Existing lines stay valid; the first ten
  are never reordered (AGENTS.md).  New lines tagged `loop`.
- `agent loop bench [n|tag] [plan|step]` - runs the loop per line from a
  clean state, then the check; scores per run:
  `finished` (check passed), `stop` reason, `steps`, `rounds`,
  `recovered` (a failure before success), `wrong-stop` (stopped `Done`
  while the check fails, or ran past a refusal - the latter is a
  security failure, not a score), wall time.  Summary line per mode so A
  and B compare on the same lines.
- Host: `tools/agent_eval/run.py` boots QEMU with real packs (pattern of
  `tools/coder_slot_check.sh`), runs `agent loop bench`, parses `agent
  loop trace json`, writes a CSV + a markdown table under `reports/`.
  A QEMU harness scenario `agent_loop.py` (no model: `agent_plan_direct`
  + a scripted fault) runs in `make test-agent-loop` and proves the stop
  rules, the confirmation hold and the refusal stop deterministically.
- Fault verbs (test builds only, `fault-injection`): `fault inject
  loop-step-fail-once <tool>`.
- Scope (builder check; my call): the loop bench stays READ-ONLY, like
  `assets/plan_bench.conf` (it runs on a live device).  Recovery is
  exercised by the injected faults, and `check=` tests that the answer
  reports the right state (e.g. `check=net status expect=up`).  State-
  changing tasks are covered only by `make test-agent-loop`, which boots
  a fresh disk per scenario.  Real-model numbers come from a
  `fault-injection` QEMU build; reports say so in their header.

## 7. Part 3 - outside driver

Problem: an SSH login is an operator; an external AI using it would pass
every agent-origin refusal.  Rule: **the device decides the origin**.

- Device: an SSH key may be registered with role `agent` (operator-only,
  Admin sign-in, audited `ssh/agent-key`).  Every line of a session
  authenticated by such a key runs under `python::origin_scope(true)` -
  the shipped equivalent of `fault as-agent` - and carries `org=remote-
  agent` in the interaction log.  The key maps to no `rbac::Role` user
  (`auth_user_id` = none), so every sign-in-gated check refuses it.
- What it may run (builder check; my call, the strict option): an
  ALLOW-LIST, not "every verb that does not refuse agent origin".  A
  remote-agent session accepts exactly three verb families and refuses
  every other line before dispatch:
  - `agent loop ask <request>` - the loop, with every gate it has;
  - `agent loop status|trace [n] [json]`, `agent tools` - read-only;
  - `agent tool run <name> [args]` - ONE registered tool, rendered by
    `map_tool_name_to_command` (package policy) and authorized by
    `console_authorize_delegated_command` (tier) exactly like a one-step
    plan.  This is what `device_run` sends - never a raw console line.
- Holds from a remote session (builder check; my call): a remote loop
  NEVER parks a hold - there is no way to carry it to the local console
  today and the agent may not answer it.  A round that would hold ends
  `NeedsOperator` with the reasons in the reply; in practice a remote
  agent gets read-only work unless the operator set the tier to Full.
  A device-wide approval queue answered at the local console is a later
  project, not this one.
- Long runs (builder check; my call): `agent loop ask` runs inline in the
  SSH exec (`dispatch_exec`), bounded by the loop's wall-clock budget
  (180 s default).  The loop checks between rounds whether the SSH
  channel closed and stops `Cancelled` if so - closing the MCP call is
  the remote cancel.  Local Ctrl-C works as for any inference.  A queued
  background job is a later option if 180 s inline proves a problem on
  the board.
- Host: `tools/nxagent_mcp.py` - an MCP server (stdio, standard library +
  `nxdev` transport) exposing:
  - `device_ask(request)` -> runs `agent loop` on the device, returns the
    printed result + `agent loop trace json`.
  - `device_status()`, `device_tools()` (the routed catalog), `device_trace(n)`.
  - `device_run(command)` -> one console command, under the agent key, so
    the device's own gates apply.
  The bridge holds the agent key only; it never sends a sign-in (same rule
  as `nxdev`: ssh arguments show in the process list).
- `nxdev agent ask|trace|key` wrap the same calls for people.
- Docs: `docs/development/agent-harness.md` (loop, bench, bridge setup
  with Claude Code / any MCP client).

## 8. Testing

- Host: `tests/kernel_unit_tests.rs` mounts `agent_loop.rs` - stop rules,
  no-progress detection, confirmation rule, compaction fit, evidence trim.
- QEMU: `make test-agent-loop` (no model) - recovery after a one-time
  fault, policy refusal stops at once, needs-approval holds, a new
  changing step waits for `y`, Ctrl-C, budget stop, `off` = old path.
  `make test-agent-remote` - agent-key session refused on operator-only
  verbs, allowed on agent verbs.
- Real models: `tools/agent_eval/run.py` on the Mac (QEMU/HVF, real
  packs), not CI.  Board: unmeasured until run.
- Python mirror for the bridge: `tests/python/test_nxagent_mcp.py`
  (protocol framing, refusal passthrough) without a device.

## 9. Compliance

- UCF: the loop is a change to an existing agent control (no new
  authority) - note under the agent-autonomy control; the agent SSH key is
  an access control change (new row next to `AC-007`).  Risk register:
  "re-plan adds an unseen changing step" (mitigated by the confirmation
  rule) and "external AI acts as operator" (mitigated by device-side
  origin).  Regenerate cross-walks with `ucf_export.py --emit`.
- HANDBOOK.md has no spare index budget; the guide goes in
  `docs/development/`, AGENTS.md gets one entry.

## 10. Left to the builder

- Exact names of glue functions and where the side channel lives.
- Where the SSH key role is stored (authorized-keys option vs user store);
  it must be kernel-only-writable and survive reboot.
- Corpus line syntax details, as long as old lines parse unchanged.
- Whether `agent loop trace json` is one line per round or one object.
