# Agent v2 — Plan-as-DAG: code reading guide

Audience: a human reviewing the agent-v2 console agent (commits `5d78a93`
… `e5a2c76`) without having written it. It explains what the subsystem
does, gives an ordered reading path with anchors, states the invariants
the design rests on, and lists the open items a reviewer should decide.

Design spec: `docs/superpowers/specs/2026-08-23-agent-v2-plan-dag-design.md`
(§ references below point at it). Build plan:
`docs/superpowers/plans/2026-08-23-agent-v2-plan-dag.md`.

> **Superseded in part (2026-10-11).** The compiled-in tool tables
> (`TOOLS`, `ALIASES`), the runtime `agent_tool_db` records, the
> `STARTER_SKILLS` literal and `.dag.json` executable skills, the planner
> prompt literals, `/etc/agentic/plan-prompt-extra.txt` and the
> `agent plan-catalog` toggle are gone. Tools, skills, planner templates
> and `router.json` are now data under `.agents/nexusai/`, held at runtime
> by `agent_registry` and ranked per request by a BM25 router whose
> `RouteSet` also drives the grammar mask. Read
> `docs/architecture/agent-skills-and-routing.md` for the current formats
> and flow; this guide remains accurate for the DAG execution, gating and
> no-new-authority invariants.

## 1. What changed, in one paragraph

Before: a natural-language console request was routed by a 4-slot keyword
array that never read command output, and the ReAct tool-call path could
only reach a hand-written 16-verb whitelist. After: an action-like request
is handed to the LLM, which answers directly *or* authors a `taskgraph`
JSON manifest; the manifest is parsed by the existing strict parser,
capped at 6 steps, checked against a declarative tool registry, executed
through the same autonomy-gated DAG executor `dag run` uses, verified
per-step by `expect` substrings, and summarized back to the operator by a
second short inference. Anything that fails falls through to the old
keyword planner. Frequently used plans can be saved as parameterized
**executable skills**.

Nothing gained new execution authority: every step still goes through
`console_delegation_required_tier` + `console_authorize_delegated_command`,
exactly like a delegated command typed by the operator.

## 2. Files

| File | Lines | Role |
| ---- | ----: | ---- |
| `src/kernel/agent_tools.rs` | 434 | Declarative tool registry (`TOOLS`, `ALIASES`), the one arg sanitizer, catalog/deny rendering. Pure, host-testable. **2026-10-11:** a façade over `agent_registry` (manifests in `.agents/nexusai/tools/<name>.json`) keeping only the arg sanitizer and deny rendering. |
| `src/kernel/agent_plan.rs` | 332 | Plan prompt, `ANSWER`/`PLAN` extraction, tools-allowed check, report prompt, `${param}` substitution. Pure, host-testable. **2026-10-11:** the prompt is assembled by `plan_template.rs` from the `planner.*` templates; the literals are gone. |
| `src/kernel/agent_skills.rs` | 227 | Storage for text skills (`.txt`) and executable skills (`.dag.json`). **2026-10-11:** text skills only; executable skills are `skills/<name>/SKILL.md` packages owned by `agent_registry`. |
| `src/kernel/cli.rs` | +~1.1k | All glue: routing gate, plan execution, `agent skill` CLI, shared DAG executor. Kernel-only, not host-testable. |
| `tests/kernel_unit_tests.rs` | +~200 | 10 host tests mounting the two pure modules verbatim. |

The split is deliberate: everything decidable without hardware lives in
the two pure modules and is tested on the host; `cli.rs` holds only what
needs the UART, the FS, and the autonomy state.

## 3. Reading path

Read in this order — each step only depends on the ones above it.

**(a) The tool registry** — `src/kernel/agent_tools.rs:65` (`TOOLS`).
*(2026-10-11: now `agent_registry` + `tools/<name>.json` manifests; the
row fields below map to manifest keys `name`, `cli_template`, `tier`,
`description`, `aliases`.)*
One row per model-callable tool: name, CLI template, delegation tier,
description. `render_command` (`agent_tools.rs:385`) is the *only*
argument sanitizer: printable ASCII, no `;`, 1–128 bytes. `ALIASES`
(`agent_tools.rs:320`) preserves the legacy whitelist's alternate spellings.
Read the module header first — it explains why `net_reach` and `vision`
are listed here but routed by hand in `cli.rs`.

**(b) The registry adapter** — `cli.rs::map_tool_name_to_command`.
Normalizes `-` to `_`, intercepts the two special-cased verbs, then does
`find` → `render_command`. This is the single translation point shared by
the ReAct tool-call path, the plan-DAG path, and saved skills.

**(c) The pure planning core** — `src/kernel/agent_plan.rs`.
`build_plan_prompt:149` (the protocol taught to the model),
`extract_plan:112` (marker scan + balanced-brace span; *no JSON parsing* —
`taskgraph::parse_manifest` stays the only parser),
`manifest_tools_allowed:133`, `plan_summary::build_prompt`,
`substitute_params:268`.

**(d) The routing gate** — `cli.rs::ConsoleChatIntents` /
`console_chat_intents`, consumed by both `build_console_chat_plan`
(legacy planner) and `console_plan_dag_candidate` (the gate). Gate = ≥2
distinct intents, or `" then "`, or zero intents with an imperative first
word. Call site: in `handle_console_chat`, placed *before* the legacy
planner. Reachability counts a selected-but-unloaded model (the glue
lazy-loads it via `console_plan_local_ready`); with no planner at all
the turn fails loudly with setup hints instead of running the keyword
heuristic.

**(e) The plan attempt** — `cli.rs::console_try_plan_dag`:
reentrancy guard → build catalogs (full for remote-first, request-
keyword-filtered `render_catalog_filtered` top-8 for the slow local
leg; 2026-10-11: both replaced by the BM25 `RouteSet`, with one widened
retry on a `need_tool:` step) → one inference (waiting animation + Ctrl-C cancel on the local
leg) → dispatch on `Answer` / `Plan` / `Malformed`. The local leg
chat-templates the plan prompt with the AUTHORING model's arch/tokenizer
kinds and prefers the dedicated PLANNER slot when one is open (`llm
planner select <n>` + `llm planner open`, Qwen2.5-0.5B by design —
see `docs/superpowers/specs/2026-08-23-planner-slot-design.md`),
lazy-loading it with byte progress; `agent plan bench` is the
validate-only ≥8/10 quality gate for any candidate author. **No-fallback
policy (operator ruling, 2026-08-23):** every rejection prints
`console: plan failed (<reason>)` plus a hint (`console_plan_dag_abort`)
and ends the turn — the legacy keyword planner is never consulted for
plan-DAG candidates, because it silently drops request parts it has no
keywords for. A Ctrl-C during planning ends the turn with `console:
cancelled` and no failure banner.

**(f) Plan execution** — `console_try_execute_plan_dag`:
parse → ≤6-step cap → `plan()` → `console_render_plan_step_commands`
(validate + translate tool names into real CLI commands, via the shared
`console_plan_step_rendered_command` predicate) → print the step preview →
`execute_dag_manifest_via_console` → build the outcome list → synthesis
inference, with a deterministic per-step printout if that inference
fails.

**(g) The shared executor** — `cli.rs::execute_dag_manifest_via_console`,
factored out of `dag run` so `dag run`, `agent skill run`, and plan-DAG
produce byte-identical output. Note
two subtleties inside: the per-step `console_authorize_delegated_command`
call (this is where autonomy is actually enforced) and the
UART-intercept branch that avoids re-arming a global intercept when one is
already active.

**(h) Executable skills** — `cli.rs::handle_agent_skill_command`
(`save`/`run`/`list`/`show`/`rm`), tiers from
`agent_skill_required_tier` (the single source of truth, also used
by `console_delegation_required_tier` so a *delegated* `agent skill
run` is gated identically), storage in `agent_skills.rs`.

**(i) Tests** — `tests/kernel_unit_tests.rs:34366` onward.

## 4. Invariants the design rests on

Check these hold when reviewing any change to the subsystem:

1. **One parser.** `taskgraph::parse_manifest` is the only JSON parser in
   the pipeline. `extract_plan` locates a span; it never interprets it.
   `repair_truncated_manifest` is the one exception in spirit and is
   deliberately not a parser: it may only *append* `}`/`]` closers to an
   unclosed span, never edit or invent content, and its output still runs
   the full strict parse -> step cap -> tools-allowed gauntlet. It
   APPENDS, so a caller reusing a buffer must `clear()` it first
   (pinned by `planslot_repair_appends_so_callers_must_clear`).
2. **The worked example is request-derived, never placeholder or foreign.**
   `push_request_derived_example` builds the one `PLAN` example from the
   first tools of THIS request's filtered catalog, and the valid tool
   names are repeated as a bare list immediately before the request.
   Board bench 2026-08-24 settled the design empirically: a realistic
   foreign example was copied verbatim (6/10 replies planned a firewall
   check for any request), placeholder syntax was copied as literal
   values, and NO example was worst of all — the model imitated the
   catalog line format and emitted no JSON. The model copies SOMETHING;
   the request-derived example makes copying the safe path. Guarded by
   `planslot_derived_example_is_itself_a_valid_manifest` and
   `planslot_example_is_derived_from_this_requests_tools`.
3. **Plan catalogs withhold `dag_*`.** A plan *is* a task-DAG and a step
   may not invoke `dag`, so listing `dag_status`/`dag_check` as plan
   tools is a guaranteed `tools-denied` trap. `plan_step_forbidden`
   hides them from PLAN catalogs only; they stay registered for the
   single-shot ReAct path.
4. **One sanitizer.** Every templated tool argument goes through
   `agent_tools::render_command`. The two hand-written exceptions
   (`net_reach`, `vision`) have *tighter* charsets, never looser.
5. **Rendering before execution is mandatory.** The executor feeds
   `step.cmd` straight to `execute_command_impl`, which knows CLI verbs
   (`fw status`), not tool names (`fw_status`). Every path that reaches
   the executor with authored steps must call
   `console_render_plan_step_commands` first. (This is exactly what
   `agent skill run` was missing — see §6.)
6. **No new authority.** Authorization is per rendered command, inside
   the executor. `ToolSpec::tier` is prompt metadata only; the
   enforcement source of truth stays `console_delegation_required_tier`.
   This covers runtime-registered custom tools (`agent tool add`; since
   2026-10-11 a manifest in `agent_registry`, formerly agent_tool_db) too:
   a manifest's tier field is prompt metadata, and its rendered command
   passes the same gate.
7. **Never a dead end, but no legacy fallback for plan candidates.** Every
   rejection in the plan path prints one line (`console: plan failed
   (<reason>)`) plus a class-matched hint, and the turn ends — the legacy
   keyword planner is never consulted for plan-DAG candidates. Two
   salvage/rewrite stages sit BEFORE that abort: over-cap manifests are
   truncated to 6 steps (2026-08-27, `truncate_plan_to_max_steps`), and
   `skill NAME` steps are spliced inline from the saved-skill library
   (2026-08-28, `expand_skill_steps`, abort reason `skill-error`). Both
   re-run the same strict gauntlet on the rewritten form.
8. **Journal stays counts + labels.** No request text, no step text, no
   model output — only static reason strings (HIPAA posture).
9. **Bounded prompts.** `render_catalog` and `plan_summary::build_prompt` append
   whole lines only, stopping before a byte cap; neither can be pushed
   past its bound by a large registry or a wide DAG. Because that
   truncation is silent, `agentv2_catalog_fits_prompt_budget` asserts the
   registry still fits `CATALOG_BUDGET_BYTES`. *(2026-10-11: the bound is
   now `router.json` `prompt_budget_tokens`, enforced by
   `plan_template::assemble`'s strict-priority budget; the same-named test
   asserts the widened worst case keeps every tool and skill line with
   >= 200 B to spare.)*
10. **No nested `dag`.** A DAG step may not invoke the `dag` verb —
   enforced twice: on the authored tool name by `taskgraph.rs:229`, and on
   the *rendered* command by `console_plan_step_rendered_command`.

## 5. Review questions, answered

Things a reviewer will reasonably suspect; each was traced.

- *Can a model-authored plan run an arbitrary command?* No. A step's
  `cmd` must resolve to a registry row; the rendered string is what runs,
  and it is built from a `&'static str` template plus a sanitized arg.
- *Can it inject a second command?* `;` and every non-printable byte are
  rejected by `sanitize_arg`, and there is no shell — `execute_command_impl`
  parses one verb.
- *Can a plan recurse into itself?* `state.dag_run_active` is armed for
  the whole `tg::execute` window and checked by `dag run`, `agent skill
  run`, and the plan path.
- *Does the 4 MiB core-0 stack tolerate the two 8 KiB inference buffers
  that are live at once (`cli.rs` plan + synthesis)?* Yes, comfortably.
- *Does a failed plan cost the operator anything besides latency?* One
  UART line and one journal entry; the turn then ends (no legacy-path
  retry for plan-DAG candidates — see invariant 7).

## 6. Fixed during this review

**1. `agent skill run` executed tool names verbatim, so saved skills did
nothing — and reported success.** `agent skill save` requires every step
to be a registry tool name (`"cmd":"fw_status"`; raw `"cmd":"fw status"`
is rejected), but the `run` path parsed, planned, and executed the stored
manifest without the tool-name → CLI translation the plan-DAG path
performs. Every step therefore ran `fw_status`, hit `unknown command (type:
help)`, and — for a step with no `expect` — still reported `ok`, giving a
run summary of `failed=0`. Introduced by `e5a2c76` (which added the
save-side allowlist without a matching render pass at run time).

Fix: one predicate, `console_plan_step_rendered_command`, now backs all
three DAG-step paths (plan execution, `agent skill save` validation,
`agent skill run`), applied step-wise by
`console_render_plan_step_commands`. It also subsumes the plan path's
separate `manifest_tools_allowed` pass — same predicate, one pass instead
of two. A stored skill that no longer renders reports the offending step
id and points at `dag run`.

**2. `dag_status` / `dag_check` routed around the parser's anti-nesting
rule.** `taskgraph.rs:229` rejects any step whose `cmd` first token is
`dag`, and the plan prompt teaches the same rule — but the parser only
ever sees the tool name (`dag_status`), so the rewrite to `dag status`
happened *after* the check. Harmless in practice (both verbs are
read-only, `dag run` is not in the registry, the reentrancy guard is armed
during execution), but the invariant was not enforced.

Fix: `console_plan_step_rendered_command` rejects a rendered command whose
first token is `dag`, so the rule now holds on the real command and for
any future registry row. Both tools stay callable from the single-shot
ReAct path (not inside a DAG); their `desc` says so.

**3. Removed skills stayed visible.** `skill_remove` / `dag_skill_remove`
"removed" a skill by writing an empty file over it — and on a name that
never existed, *created* one — while the listings enumerate filenames. So
`agent skill rm x` left `x` in `agent skill list` and in the planner's
skill catalog, with `show`/`run` reporting not-found.

Fix: both removes now `fs::delete_path`, reporting `not-found` instead of
silently succeeding; both listings skip zero-byte entries, so tombstones
left by a pre-fix filesystem disappear from the listing and the prompt.

**4. The prompt catalog was 69 bytes from silently truncating.** The plan
prompt renders the tool catalog into a 2048-byte budget and drops whole
lines past it — in declaration order, so an overflow hides the
*most recently added* tools from the model with no signal. The rendered
registry was already at 1979 bytes.

Fix: the budget is now `agent_tools::CATALOG_BUDGET_BYTES`, shared by the
kernel call site, and `agentv2_catalog_fits_prompt_budget` asserts every
`TOOLS` row survives a render at that budget. Verified by temporarily
lowering the budget: the test fails with `tool "dag_check" dropped`.
*(2026-10-11: `CATALOG_BUDGET_BYTES` is gone with `render_catalog`; see
invariant 9.)*

**Board smoke still owed.** Items 1–3 live in `cli.rs`/`agent_skills.rs`,
which the host suite cannot mount. On hardware: `agent skill save demo
<path>` → `agent skill run demo` must print real command output per step
(not `unknown command`); `agent skill rm demo` → `agent skill list` must
no longer show `demo`, and a second `rm` must report `not-found`.

## 7. Open items for the reviewer to decide

1. ~~Skills are catalog-only in v1.~~ **Resolved 2026-08-27/28, in two
   moves:** first the plan prompt stopped listing skills entirely (a
   catalog the model is forbidden to use is a contradiction a small author
   resolves unpredictably); then `agent_plan::expand_skill_steps` made them
   genuinely invocable — a `"cmd":"skill NAME"` step splices the saved
   manifest inline (fresh `sk<N>s<M>` ids, needs rewired root←incoming /
   dependent→terminal), bounded by `CONSOLE_PLAN_EXPANDED_MAX_STEPS = 12`,
   re-running the same strict gauntlet. The prompt lists executable skills
   only when they exist. Parameterized skills stay operator-run
   (`agent skill run name k=v`); expansion refuses them with
   `skill-needs-params`.
2. **Gate cost.** An imperative first word with zero matched intents (e.g.
   "check my email") buys a full plan-authoring inference before falling
   back. That is the spec'd behavior; worth confirming it's still wanted
   now that it is observable on the board.

## 8. Guidelines for extending this code

- **Adding a tool:** prefer the runtime path first — `agent tool add`
  registers a manifest with no rebuild; to ship it, add
  `.agents/nexusai/tools/<name>.json` (2026-10-11; formerly an
  agent_tool_db record or a `ToolSpec` row — there is no Rust tool table
  any more, see `agent-skills-and-routing.md` §8). Verify its `tier` by tracing
  `console_delegation_required_tier` for the *rendered command string* —
  several verbs land on a different tier than they look (`sshd status` is
  `Full`; `rag build` is `Full`). Never derive the tier from how read-only
  the verb appears.
- **Needing a different arg shape:** prefer widening the template model
  over adding a third hand-written branch in `map_tool_name_to_command`.
  Each exception is one more sanitizer to audit.
- **Anything decidable without hardware goes in `agent_plan.rs` or
  `agent_tools.rs`,** so it can be host-tested by mounting the real source
  (`#[path]`), not a mirror. Keep both modules `alloc`/`core` only: no
  statics, no `unsafe`, no recursion, no reachable panics.
- **Any new path into `execute_dag_manifest_via_console`** must (a) hold
  the `dag_run_active` guard, (b) render steps first, (c) own its "start"
  journal entry — the executor journals only the final outcome.
- **New fallback reasons** are static `&'static str` labels. Never
  journal model output or operator text.

## 9. Latency: knobs and instrumentation (2026-09-26)

Plan turns on the local planner are dominated by LLM prefill/decode; the
prompt is engineered so the schema+rules block is a byte-stable KV-prefix
(§ "KV-prefix placement" in `agent_plan.rs`), so a repeat turn should show
a large `reused` count. Per-turn visibility (gated by `agent
plan-verbose`, default OFF — see knobs below):

- `console: plan infer -> prefill reused=<r> computed=<c>, decode <n> tok in
  <ms> ms` — printed after every local plan-leg infer
  (`console_plan_infer_local`; data from
  `llm_engine::last_prefill_stats()` + `last_decode_timing()`). A low
  `reused` on a repeat turn means the prompt-prefix invariant regressed;
  `computed` × ~146-335 ms/token is the board prefill cost.
- `console: plan phase -> authoring <ms> ms` / `console: plan phase ->
  synthesis <ms> ms` — wall time of the two `console_plan_infer` calls in
  a plan turn.

A plan turn shows a 1 Hz `console: planning with <model>` waiting
animation during inference (CR-overwritten, cleared on completion) — kept
because on the PRIMARY author (1.5B, cold cache) a silent console reads
as frozen (board 2026-08-23 "froze" report; the 2026-09-26 silent
experiment lasted one day).  Removed for good: the pre-run plan preview
pass — the DAG executor's `dag: [i/N]` lines carry the same information
during execution.

Since 2026-11-02 the interactive turn prints a checklist instead of the raw
reply and full dumps:

```
plan check_cpu · 7 steps
  repaired: head 'llm-health' -> 'skill llm-health'
  ✓ [1/7] htop  1.2s
      CPU[||||||||                      ]  27%   Tasks: 8, 8 running
      ...
      … 34 more lines: dag output 1
  done: 7 ok · 12.3s
answer (model-written; check it against the output above)
```

Since 2026-12-22 the last part is printed only for a question
(`plan_summary::wants_answer`: "how much memory is free", "show the counters
and tell me ..."). A request that only asks to show or run something ends at
the checklist, which already holds the output. The primary model writes the
answer when it is loaded (the 0.5B planner copied its prompt back), the prompt
is `assets/agent/plan_summary.txt`, and `plan_summary::check` drops a reply
that repeats the prompt, holds a figure no output shows, reports a failure
that did not happen or leaves a real one out (`no summary: ...`). A yes/no
question about something no output names gets no answer at all. The check
does not prove meaning: a sentence without a wrong figure can still be wrong.
A request with several questions is asked one part at a time, each over the
output of its own command (`plan_summary::question_parts`), so no part is
merged away. With a remote model first, every request gets a summary, checked the same way.

Rows are named by the rendered command, since step ids are often generated
(`sk1s3`). A step that succeeds shows its first paragraph, at most five lines
clipped to the console width; a failed step prints whole. `dag output [n|id]`
returns the last run's captures (RAM only, 8 KiB intercept per step), and
`dag run --brief <path>` renders an operator manifest the same way.
`agent plan-verbose on` restores the raw reply, the prompt banners and the
`dag: [i/N]` lines. So does any output capture (SSH exec, tool calls, the python
bridge), and `dag run` and `agent skill run` keep their plain format.

Operator knobs:

- `agent plan-synthesis on|off|status` (default ON) — `off` drops the
  model-written answer to questions (a second infer: prefill + up to 160
  decode tokens); the checklist stays. The plan
  itself is unaffected. This is the largest single latency saving on
  RK3588-class hardware (~30-60 s per plan run).
- `agent plan-verbose on|off|status` (default OFF) — gates the per-turn
  timing diagnostics (`console: plan infer -> prefill reused=<r>
  computed=<c>, decode <n> tok in <ms> ms` and `console: plan phase ->
  authoring|synthesis <ms> ms`). The engine records the underlying stats
  regardless; the flag only controls the prints. Turn it on for A/B work —
  a low `reused` on a repeat turn means the prompt-prefix invariant
  regressed.
- `agent plan-repair on|off|status` (default ON) — deep salvage of broken
  plan envelopes; unchanged.
- The biggest existing quality+speed lever is a configured planner slot
  (`llm planner ...`): the 0.5B-class planner authors plans ~3× faster
  than the primary 1.5B and keeps the primary model's KV cache untouched.
- Boot autoload (2026-09-26): once the planner slot is selected
  (`llm planner select <n>`, persisted in the model registry — auto-selected
  on planner-bearing board images; since 2026-10-10 `llm planner open` and
  the plan-turn lazy-load also auto-select the smallest active non-chat
  slot when the operator never made an explicit planner choice), the boot
  sequence loads AND warms the planner (`llm_engine::warmup_planner`) in
  both the eager path (main.rs) and the board console-ready path
  (cli.rs `init()`, `board-local-llm`), so the first plan turn no longer
  pays the pack read + NPU staging mid-session.
- Resident-or-fail planner loads (2026-09-28): all planner load paths
  (boot eager, board console-ready, `llm planner open`, and the plan
  turn's lazy load) go through
  `llm_engine::load_planner_model_resident_with_progress`, which
  temporarily raises the residency policy to REQUIRE.  Board evidence:
  the 1.5B primary CANNOT be resident (1.06 GiB pack + ~1.5 GB INT8 NPU
  staging + KV/workspace overflows the ~3 GiB bump heap — `resident_kb=256`
  measured, SD paging is mandatory), but the 0.5B planner fits.  A paged
  planner would silently re-introduce the SD-streaming decode cost the
  slot exists to remove, so a residency failure is LOUD (boot line /
  `llm: planner needs FULL residency`) and leaves the planner unloaded
  rather than silently degraded.
- Plan-prefix prewarm (2026-09-26): `cli::prewarm_plan_kv` forwards the
  byte-stable prompt head (`agent_plan::build_plan_prompt_static_prefix`,
  templated) with a zero decode budget at boot / `llm planner open`, so
  even the FIRST plan turn prefills only the request-derived tail
  (measured: reused=552 computed=425 instead of computed=976).  Manual
  re-warm: `agent plan warm` — useful after a chat session evicted the
  primary model's plan prefix (the planner slot's prefix survives, since
  the planner only ever authors plans).
- *(Superseded 2026-10-11: `agent plan-catalog` and the stable
  full-catalog prompt were removed. The router puts a per-request tool
  list below a stable `Tools:` head instead, so the prewarm still caches
  the system/schema/rules prefix; `router.json` `k` is the knob.)*
  Stable full-catalog prompt (2026-09-27, default, `agent plan-catalog
  full|filtered|status`): `agent_plan::build_plan_prompt_stable` renders
  the FULL registry catalog with a request-independent worked example, so
  everything above the "Request:" line is byte-stable.  The prewarm then
  caches ~95% of the prompt — measured in QEMU: warm forwards 1524 tok
  once, and a plan turn prefills `reused=1519 computed=27` (was
  computed=425).  Trade-off vs the filtered 12-tool subset (12 relevant
  tools beat 32 marginal ones for a 1.5B author, 2026-08-23): tool-choice
  quality with the full catalog must be validated by an `agent plan
  bench` sweep on the real author; `agent plan-catalog filtered` restores
  the old prompt for A/B.  A host test
  (`planslot_stable_prompt_is_request_independent_above_request_line`)
  pins the byte-stability invariant.
- Reload policy (2026-09-26): the error-triage remediation
  (`agent_control::remediate_reload_selected_model`) never unload+reloads
  a resident model — a latched transient error (timeout/Ctrl-C) is
  soft-cleared via `llm_engine::clear_last_error()` and journaled as
  `resident-model-kept`.  The load path only runs when nothing is
  resident.  Operator-initiated reloads (`llm reload` / `llm open
  selected`) are unchanged.
