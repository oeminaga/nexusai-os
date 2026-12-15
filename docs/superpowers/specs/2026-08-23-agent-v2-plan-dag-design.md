# Agent v2 — Plan-as-DAG, Tool Registry, Executable Skills

Date: 2026-08-23
Status: draft for review
Scope: phases P1+P2 of the agent-v2 program (P3 local-parity and P4
task-ledger are follow-on sub-projects with their own specs)

## Problem (evidence-backed)

The console agent is single-step, keyword-routed, unverified, and
forgetful (survey 2026-08-23): the planner is a 4-slot keyword array
that never reads command output (cli.rs:15295, 16755); the ReAct loop
exits after one tool without a cloud key (cli.rs:2341); the tool
whitelist is 16 read-only verbs (cli.rs:2071); `taskgraph` — the
repo's real multi-step engine with `needs`/retries/`expect` — is
reachable only by hand-typed `dag run`.

## Design summary

Natural-language requests that need action become LLM-authored
`taskgraph::DagManifest`s, validated by the existing strict parser,
executed through the existing autonomy-gated DAG executor, verified by
per-step `expect` signals, synthesized into a final answer from the
`DagRunReport`, and journaled. Tools the model may use come from a
single declarative registry. Frequently used plans can be saved as
named, parameterized EXECUTABLE SKILLS and instantiated by the planner
or the operator.

Non-goals (this sub-project): replacing the keyword predicates (they
remain the deterministic fast path and the fallback), multi-turn task
state (P4), local ReAct parity (P3), agent_runtime roles (future),
remote-skill sharing, skill marketplaces.

## Components

### 1. `src/kernel/agent_tools.rs` — tool registry (pure + const)

```rust
pub struct ToolSpec {
    pub name: &'static str,        // snake_case, e.g. "fw_status"
    pub cli_template: &'static str,// e.g. "fw status" or "rag query {arg}"
    pub tier: ToolTier,            // Advisory | Staged | Full (mirrors console tiers)
    pub expect_hint: &'static str, // "" or substring hinting success, e.g. "fw:"
    pub desc: &'static str,        // one line, shown to the model
    pub takes_arg: bool,
}
pub const TOOLS: &[ToolSpec] = &[ /* initial ~30 entries: every verb the
    current whitelist maps, plus the read-only status/query family
    (storage, sshd, servers, omop, rag, llm status, dag status, net,
    wifi, fw, npu status, agent journal), plus Staged actions the tiers
    already allow (rag build, llm open, dag run of saved skills). */ ];
```

- `pub fn find(name: &str) -> Option<&'static ToolSpec>` (exact match).
- `pub fn render_catalog(out: &mut String, max_bytes: usize)` — the
  model-facing list ("name — desc"), truncation-safe, used by both the
  planner prompt and the ReAct system prompt.
- `pub fn render_deny_list(out: &mut String)` — replaces the stale
  hard-coded 9-verb deny message.
- `cli.rs::map_tool_name_to_command` is REWRITTEN to consult the
  registry (template + `{arg}` substitution, arg sanitized: printable
  ASCII, no `;`|newline, ≤128 bytes), keeping its signature. The ReAct
  whitelist therefore grows from 16 to the registry without logic
  changes.
- Per-call authorization is unchanged: the rendered command still goes
  through `console_delegation_required_tier` +
  `console_authorize_delegated_command`; `ToolSpec::tier` is
  advisory metadata for prompt-building (the enforcement source of
  truth stays the existing tier function).

### 2. `src/kernel/agent_plan.rs` — planning core (pure, host-tested)

- `pub fn build_plan_prompt(request: &str, tools: &str, skills: &str,
  out: &mut String)` — instructs the model to answer with EITHER
  `PLAN\n<json manifest>` (the exact `taskgraph` JSON grammar, with a
  worked example, ≤6 steps, each step MUST name a registry tool or a
  saved skill, `expect` encouraged) or `ANSWER\n<text>` for pure Q&A.
- `pub fn extract_plan(reply: &str) -> PlanDecision` where
  `PlanDecision { Answer(&str), Plan(&str /*json span*/), Malformed }`
  — finds the fenced/labelled JSON block, tolerant of surrounding
  prose, NO JSON parsing here (taskgraph::parse_manifest is the only
  parser).
- `pub fn manifest_tools_allowed(m: &DagManifest, lookup: &dyn Fn(&str)
  -> bool) -> Result<(), u32>` — every step's first token must be a
  registry-rendered command or `skill`; returns offending step index.
- `pub fn build_report_prompt(request: &str, report: &DagRunReport,
  ids: &[String], out: &mut String)` — the synthesis prompt: per-step
  ok/failed/skipped + attempts, asking for a ≤4-sentence operator
  answer that states failures plainly.

### 3. Executable skills (extends `agent_skills.rs` + CLI)

- Storage: `/etc/agentic/skills/<name>.dag.json` — a `taskgraph`
  manifest with `${param}` placeholders in `cmd`/`expect` values.
  Existing `.txt` text skills are untouched (different suffix).
- Pure core (in `agent_plan.rs`): `pub fn substitute_params(manifest:
  &str, params: &[(&str, &str)]) -> Result<String, SkillError>` —
  `${name}` replacement, params validated `[A-Za-z0-9_-]{1,32}` name /
  ≤128-byte printable value, unresolved placeholder → error naming it.
- CLI:
  - `agent skill save <name> <manifest-path>` — validate (parse +
    plan + tools-allowed) then copy into the skills dir (Staged).
  - `agent skill run <name> [k=v ...]` — substitute, validate,
    execute via the DAG executor (Full, same as dag run).
  - `agent skill list / show <name> / rm <name>` (Advisory).
- Planner integration: `render_catalog`-style skill list (name + step
  count + params) appears in the plan prompt; a plan step may be
  `skill <name> k=v` which the executor expands inline (one level, no
  nested skills — reuse the dag-reentrancy stance).

### 4. Console glue (cli.rs)

Routing (inside `handle_console_chat`, before the legacy keyword
planner): if the request classifies as ACTION-LIKE (existing
`wants_*` predicates matched ≥2 distinct intents, or an explicit
"then"/"and then"/multi-clause marker, or no keyword predicate matched
at all but the request starts with an imperative verb) AND an LLM is
reachable (remote or local), attempt plan-DAG:

1. Build plan prompt (registry catalog + skills + request), infer
   (remote-first; local with a 192-token budget).
2. `extract_plan`: `Answer` → print as today's chat answer.
   `Malformed`/parse/validation failure → journal
   ("agent-plan", false, reason) and FALL THROUGH to the legacy
   keyword path (never a dead end).
3. `Plan` → parse_manifest → plan() → tools-allowed check → print the
   step list (`console: plan 1/N -> <id>: <cmd>`), then execute via
   the SHARED DAG executor (the `ConsoleExec` from dag run, factored
   to be callable from both sites — nesting-safe intercept, per-step
   authorization, reentrancy guard all inherited).
4. Feed `DagRunReport` through `build_report_prompt` → short LLM
   synthesis → print; journal ("agent-plan", ok, counts).

Autonomy: plan execution is delegated command execution — each step
is gated exactly like today's delegated commands; an Advisory-only
session will see Staged/Full steps refused (reported as failed steps
in the summary, matching dag-run semantics).

## Security / compliance

- No new execution capability: every step passes the existing tier
  gates; manifests go through the existing strict parser (caps,
  reentrancy, cycle witness).
- Journal stays counts+labels only (no request text, no step text).
- Skill files live on the encrypted FS; `skill save` re-validates on
  every load (a hand-edited file that no longer parses refuses to run).
- The plan prompt hard-caps steps at 6 (< taskgraph's 64) to bound
  blast radius of a confused model; `expect` strings from the model
  are data (substring match only).

## Testing (host, `#[path]`-mounted pure cores)

- agent_tools: catalog/deny rendering bounded + deterministic;
  template `{arg}` substitution + sanitization (injection attempts:
  `; reboot`, newline, over-length → rejected).
- agent_plan: extract_plan on labelled/fenced/prose-wrapped/malformed
  replies; tools-allowed pass/fail with step index; substitute_params
  (missing param, bad name, nested `${`, `$${` literal); report-prompt
  golden render.
- Skill round-trip: manifest with params → substitute → parse → plan.
- No-panic sweeps on extract_plan/substitute_params over adversarial
  bytes.
- CLI/LLM glue is board-tested (standing smoke queue), consistent with
  prior sub-projects.

## Build sequence (plan input)

1. agent_tools.rs registry + rendering + map_tool_name_to_command
   rewire, tests.
2. agent_plan.rs (prompt build, extract, tools-allowed, report
   prompt), tests.
3. Skills: substitute_params + agent skill CLI (save/run/list/show/rm).
4. Console glue: routing gate, shared executor refactor, synthesis,
   journaling; kernel gate + full suite.
