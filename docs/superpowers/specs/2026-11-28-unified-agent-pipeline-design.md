# Unified agent pipeline — design

Date: 2026-11-28. Status: **proposal, not approved, no code written.**
Owner decision needed on the open questions at the end.

## Goal

One pipeline for every console line that is not a literal command: one
model, one routing decision, one prompt formatter, one tool registry, one
validate/repair loop, one autonomy gate. Today those exist several times
over, each with its own memory, cached prefixes and code.

The same pipeline must handle a conversation whose intent changes from line
to line (a question, then "show that as a window", then "run it hourly")
without the operator switching modes.

## What exists today (code survey, 2026-11-28; nothing here was measured at run time)

| Area | Today | Where |
| --- | --- | --- |
| Models | primary 1.5B + planner 0.5B resident | `llm_engine.rs` slots; planner ~380 MiB + its NPU staging |
| "What kind of request?" | 47 keyword predicates, BM25 router, three model gates | `console_predicates.rs`, `agent_router.rs:525`, `gate_prompt_parts` `cli.rs:20680` |
| GUI template choice | decided three ways: gate-gui probe, keywords, the synthesis reply's `template=` | `gui_templates.rs:871`, `:680`, `:1549` |
| Cached system-prompt prefixes | 7 arms on two models; the raw region's 384 MiB is full | `kv_raw_region.rs:61-105`, `cli.rs:20794` |
| Same text cached twice | gate prompt on both models; template catalogue in `gui` and `gate-gui` | `cli.rs:20504`, `:20703` |
| Chat-template formatters | four, already drifted (one lacks the OLMoE arm) | `cli.rs:10987`, `:20633`, `:27299`, `llm_engine.rs:21080` |
| Tool registries | compiled-in table, data-driven registry, console ReAct path, plus Python's own | `tool_registry.rs`, `agent_registry.rs`, `cli.rs:3703`, `agent_os.py:401` |
| Repair / retry loops | separate for plans and for scripts | `agent_plan.rs:572`, `cli.rs:27662`, `cli.rs:1747`, `nxui_script.rs` |
| Autonomous loop | own hard-coded prompt and action allow-list | `autonomous.rs:420`, `:302` |

## Measurements this design rests on (host / Mac, 2026-11-28)

- Qwen2.5-Coder-1.5B is the best author of both artefacts we generate:
  NXUI scripts 16 of 26 runnable (previous primary 10), plans 8 clean of 10
  (previous primary 7, 0.5B planner 6). `tools/local_synth_eval/README.md`,
  `tools/plan_bench_mac.sh`.
- Router-first plans passed the Mac bench 10 of 10 with 9 needing no model
  (2026-11-20).
- Thinking modes and 3B–4B models did not beat it; blind-resample retries
  were worse than feedback retries.

Board numbers for any of this: none yet.

## Design

### 1. One model

Qwen2.5-Coder-1.5B is the only resident language model. (The Makefile default
primary was switched on 2026-11-28; the planner slot is still loaded.)
Retiring the 0.5B frees its weights, NPU staging and its three prefix arms.

Gate before removal: short-probe latency on the board with the 1.5B must be
acceptable (see open question 1).

### 2. One routing decision per line

```
console line ── literal command? ──► run it
      │ no
      ▼
  BM25 over tool/skill/template manifests   (no model, deterministic, logged)
      │ confident ──► route + parameters known ──► execute
      │ not confident
      ▼
  ONE route probe on the model, grammar-constrained:
      {route: chat | knowledge | tool | plan | template | script | program,
       target: <tool/skill/template id or none>,
       params: {...}}
      ▼
  execute the route
```

- Input to the probe: the line plus the last few turns, so intent can change
  between lines.
- The probe replaces `gate`, `gate-planner` and `gate-gui`, and the keyword
  predicates become router data (examples in manifests) wherever possible.
  Predicates that encode a board-diagnosed fix stay until a bench covers them.
- Chat is a route, not a fallback path.

### 2a. The `program` route (added 2026-11-29)

Two different things are called a plan.  An agent plan is an ordered list of
existing tools, and the router can often assemble it with no model.  A
program plan decides what to build — screens, shared data, handlers — and
always needs a model that understands code.  Today the device has only
single-shot script writing (one script, about 1,500 tokens, 3,072-token
context), so a request larger than one script has nowhere to go.

`program` is a seventh route for those requests, on the same model:

1. **Outline.**  One grammar-constrained call returns the parts of the
   program: id, purpose, the widgets or functions it owns, and the names it
   shares with other parts.
2. **Part by part.**  Each part is written in its own call that sees the
   outline and only its own piece, so it fits the context window.  A part
   that matches a GUI template is rendered from the template, not written.
3. **Check each part** with the existing gate and the shared repair loop.
4. **Assemble** the parts and gate the whole script once more.

The same flow works with a remote author when the request is beyond a 1.5B.
Expectation to verify, not a result: decomposition lets the model build a
multi-window app from pieces it gets right individually (16 of 26 on single
windows); it will not make a 1.5B reliable on large or intricate programs.
Needs its own bench before it ships.

### 3. One prompt formatter, three prefix arms

A single function frames system/user/assistant text for every architecture
the kernel loads. Cached prefixes shrink to `route`, `plan`, `script` (the
chat system prompt keeps its EFS2 snapshot). The template catalogue is cached
once.

### 4. One tool registry

`agent_registry` (data under `.agents/nexusai/`) is the only registry. The
compiled-in `tool_registry.rs` table and the console ReAct mapping are
retired or reduced to callers of it. `agent_os.py` calls the kernel registry
and router through the FFI instead of keeping its own registry, matcher and
validator.

### 5. One validate / normalise / retry skeleton

Plans and scripts share one loop with pluggable validators:
generate → normalise mechanically → validate → (feedback retry, max 3).
Feedback retries are kept; blind resampling measured worse.

### 6. One autonomy gate

Every executed action from any route — chat tool call, plan step, skill,
generated script, autonomous tick — passes the same `agent autonomy`
(`off | advisory | staged | full`) and tool-tier check and writes the same
audit row. The autonomous loop's private allow-list is removed. The default
stays `staged`.

## Order of work

1. Single model (in progress). 2. Prompt formatter (pure refactor, lowest
risk, fixes the OLMoE drift). 3. Route probe + snapshot arms. 4. Registry.
5. Repair skeleton. 6. Autonomy gate consolidation.

Each step lands behind the existing gates: `make test-agent-route`,
`test-agent-plan-run`, `test-gui-templates`, the Mac plan bench and
`tools/local_synth_eval`.

## Not in scope

- A second, embedding-based retriever beside BM25 (worth evaluating after
  step 3; it would close BM25's paraphrase gap without a second LLM).
- Grammar-constrained NXUI decoding and fine-tuning the model on NXUI.
- Speaking the model's native tool-call format.

## Risks

- Short probes are slower on a 1.5B than on the 0.5B; fewer probes per
  request should offset it, unmeasured.
- The keyword predicates carry many dated board fixes; removing them without
  a covering bench will regress behaviour.
- `cli.rs` is the largest file in the kernel and other sessions edit it;
  this needs a branch and small steps.
- Benches are small (10 plan requests, 26 GUI tasks). Grow both to about 50
  before using them to gate the removals.

## Open questions for the owner

1. What probe latency on the board is acceptable for retiring the 0.5B?
2. Should `agent_os.py` keep any independent logic for offline/host use?
3. Is a per-tool-group autonomy setting wanted, or are the four global modes
   enough?
