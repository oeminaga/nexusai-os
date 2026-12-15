# Agent planner router and data-driven skills/tools — design

Date: 2026-10-11
Status: approved in conversation, awaiting spec review
Supersedes: the request-filtered catalog (`render_catalog_filtered`), the
hard-coded `agent_tools::TOOLS` / `ALIASES` tables, `STARTER_SKILLS`, and the
planner prompt literals in `agent_plan.rs`.

## 1. Problem

`agent plan bench` on the Orange Pi 5B with `qwen2.5-1.5b-instruct-q4` scores
1/10. Investigation (2026-10-11) confirmed grammar-constrained decoding is
wired correctly end to end; the failures are reasoning failures in open
positions: the model picks a grammar-legal but wrong tool (`missing-tools`),
invents a tool name that is not registered (`tools-denied`), or degenerates
into repeated `PLAN {...}` blocks until the token cap (`malformed`).

Two structural causes make the 1.5B's job harder than it needs to be:

1. It is shown 42+ tools for every request. The existing filter is an ad-hoc
   word-overlap heuristic with a Rust-literal stopword list, and the grammar
   mask is built from the full registry independently of what the prompt
   shows, so the mask can admit tools the prompt never offered.
2. Skills are nearly invisible: only skill names reach the prompt, there are
   three disjoint skill stores, and nothing decides which skills are worth
   injecting for a given request.

Additionally the owner has set two design constraints for this area:

- **No hard-coding of prompts, skills, or knowledge in Rust source.** They
  must be data, editable without recompiling the kernel.
- **Use standard, well-established patterns** — name the convention each
  piece follows; bespoke tricks are a smell.

## 2. Goals and non-goals

Goals

- A router stage selects, per request, the subset of tools and skills the
  planner sees, and the grammar mask is derived from that same subset.
- Tools, skills, prompt templates, and router parameters are data files in a
  hidden repo tree, compiled into a seed bundle, overlaid by on-device edits.
- Skills are first-class retrieval candidates with metadata that decides
  injection (`always` / `on-match` / `never`).
- One coverage/retry policy on the live path: one widened retry, then surface
  the considered set.
- Router correctness is host-testable and CI-gated independently of the LLM.

Non-goals

- Changing parameterised skill expansion, the taskgraph DAG runner, or the
  genesis blueprints.
- Dense (embedding) retrieval. The manifest schema leaves room for it.
- An LLM-as-router second pass.
- Folding `/opt/nxskills` (host-exported Markdown skills) into the device
  skill tree — a later migration once the format below is in place.

## 3. Patterns followed

| Piece | Convention |
|---|---|
| Tool selection | Retrieval-augmented tool selection, BM25 top-k (LangChain tool retriever, Gorilla/ToolLLM) |
| Tool manifest | MCP / OpenAI-function style JSON manifest |
| Skill package | `SKILL.md` with YAML frontmatter, one directory per skill, progressive disclosure (router sees name+description; body injected only when selected) |
| Retrieval signal | Sample utterances per candidate (Dialogflow/Alexa intent examples) |
| Prompt templates | Mustache-subset `{{name}}` placeholders, no logic |
| Defaults vs. edits | Compiled-in defaults + filesystem overlay, never clobber user-modified files |
| Failure handling | Retry-once-with-feedback, then fail with context |
| Escape hatch | Reserved `need_tool:<words>` sentinel the model may emit instead of forcing a wrong tool |

## 4. Data model

### 4.1 Source tree (repo, hidden, host-editable)

`.agents/skills/` already holds host-side developer skills (SonarQube,
security). Device data therefore lives in its own subtree:

```
.agents/nexusai/
  tools/<name>.json              # built-ins migrate here; same schema as runtime customs
  skills/<name>/SKILL.md         # directory name == skill name
  prompts/planner/
    system.md  schema.md  rules.md  example.md  layout.md
  router.json
```

On device this mirrors to `/etc/agentic/{tools,skills/<name>/SKILL.md,
prompts/planner}` and `/etc/agentic/router.json`.

### 4.2 Tool manifest (`tools/<name>.json`)

```json
{
  "name": "fw_status",
  "description": "Show firewall default policy and active rules",
  "parameters": { "host": { "type": "string", "required": false } },
  "cli_template": "fw status {host}",
  "tier": "advisory",
  "plan_step": true,
  "examples": ["check the firewall", "audit firewall rules", "what is the default policy"],
  "tags": ["firewall", "security", "network"],
  "aliases": ["firewall_status"]
}
```

- `name`, `description`, `cli_template`, `tier` required; others default to
  empty / `plan_step: true`.
- `tier` ∈ `advisory | staged | full` (existing `ToolTier`).
- `plan_step: false` replaces `plan_step_forbidden` (today: `dag_*` prefix).
- `aliases` absorbs the hard-coded `ALIASES` table.
- Unknown keys are rejected (keeps today's `.tool` strictness).
- `cli_template` may not contain `; | & $` backtick, CR or LF — the rendered
  template is one console command line (the old `.tool` parser's guard).
- Names (tool, skill, parameter) are `^[a-z0-9][a-z0-9_-]{0,23}$` and the
  file is named after the tool: EFS2 caps a path component at 32 bytes, so
  `<name>.json` must fit (amended 2026-10-11, Task 8 fix round). Aliases
  are never file names and keep the 32-character limit. Tool names,
  aliases and skill names share one namespace (collision = load error).
- Limit: 128 manifests; a manifest over 2 KiB is rejected.

### 4.3 Skill package (`skills/<name>/SKILL.md`)

```markdown
---
name: error-triage
description: Collect recent error logs, scan for threats, journal findings
examples:
  - run the error triage workflow
  - triage recent errors
tags: [logs, security, triage]
inject: on-match          # always | on-match | never
tier: staged
params:
  host: { type: string, required: false }
cost_tokens: 180
---
Guidance shown to the planner when this skill is selected (optional, short).

```json
{ "steps": [ { "id": "logs", "cmd": "log_recent" },
             { "id": "scan", "cmd": "agent_workflow_scan", "needs": ["logs"] } ] }
```
```

- Frontmatter keys: `name` (must equal the directory name), `description`
  (required), `examples`, `tags`, `inject` (default `on-match`), `tier`,
  `params`, `cost_tokens` (required; the loader measures the body with the
  existing ~4 bytes/token estimate and rejects a package whose body exceeds
  the declared cost — the number is a budget the author commits to).
- Body: optional guidance paragraph(s) followed by exactly one fenced `json`
  block holding the taskgraph (today's `.dag.json` content, `${param}`
  substitution unchanged).
- `inject` semantics: `always` → pinned into every planner prompt (at most
  `router.json: max_always_skills`); `on-match` → competes in BM25 ranking;
  `never` → `skill run` only, never offered to the planner.
- The four `STARTER_SKILLS` become four packages in this tree.

### 4.4 Prompt templates (`prompts/planner/*.md`)

- `system.md` identity + ANSWER/PLAN protocol; `schema.md` PLAN JSON schema and
  step rules; `rules.md` operator rules (absorbs
  `/etc/agentic/plan-prompt-extra.txt`); `example.md` few-shot template using
  `{{tool_1}}`, `{{tool_2}}`, `{{request_words}}`; `layout.md` section order
  using `{{system}} {{schema}} {{rules}} {{example}} {{tools}} {{skills}}
  {{request}}`.
- Placeholders are the `{{identifier}}` form only — no sections, loops, or
  logic. Rendering is data-independent Rust.
- Stored on device through the existing `prompts.rs` encrypted store
  (`/etc/agentic/prompts/<name>.bin`, vault key, compiled-in fallback), key
  names `planner.system`, `planner.schema`, `planner.rules`,
  `planner.example`, `planner.layout`. `llm prompt set|show|reset` already
  manages that store; it gains these keys.

### 4.5 Router parameters (`router.json`)

```json
{
  "k": 8, "widen": 2, "min_hits": 2, "score_floor": 0.5,
  "bm25_k1": 1.2, "bm25_b": 0.75,
  "max_always_skills": 2,
  "prompt_budget_tokens": 1400, "skill_body_budget_tokens": 400,
  "stopwords": ["the", "a", "and", "then", "please", "show", "me", "..."]
}
```

All fields required; the validator rejects unknown keys and out-of-range
values (`k` 1..=32, `widen` 1..=4).

## 5. Router (`src/kernel/agent_router.rs`)

Leaf module: `alloc` only, no FS, no LLM, host-testable.

- Candidates: every tool with `plan_step: true` plus every skill with
  `inject: on-match`. Document text = `name` + `description` + `examples` +
  `tags` + `aliases`.
- Tokenizer (shared with query side): lowercase ASCII, split on
  non-alphanumeric, drop `router.json` stopwords, strip a trailing `ing` or
  `s`. No Rust-literal word lists.
- Scoring: Okapi BM25 with `k1`, `b` from `router.json`; average document
  length computed at index build.
- Result: `RouteSet { tools: Vec<ToolId>, skills: Vec<SkillId>, widened: bool,
  scores: Vec<(CandidateId, u16)> }` = top-`k` candidates with score ≥
  `score_floor`, then `always` skills appended. If fewer than `min_hits`
  candidates clear the floor, `RouteSet` contains the full candidate list and
  `widened = true` (preserves today's full-catalog fallback and bench parity).
- Index built once after manifests load; rebuilt on any `agent tool|skill
  add|edit|rm`. ~60 documents; no caching.
- The `RouteSet` is the single input to both prompt assembly (§6) and the
  grammar mask (§7). This removes the current independent mask source
  (`llm_engine.rs:547-561`).
- CLI: `agent route "<request>"` prints the ranked candidates with scores and
  the resulting set (the debugging surface that does not exist today).

## 6. Prompt assembly

`build_current_plan_prompt` becomes: load templates from the `prompts.rs`
store → render `{{tools}}` and `{{skills}}` from the `RouteSet` → substitute
into `layout.md`.

- `{{tools}}`: one line per routed tool, `name (+arg) — description`
  (today's line format, kept so prior evals stay comparable).
- `{{skills}}`: `skill NAME — description` for every routed and pinned skill;
  for each, the body guidance paragraph is appended while the running total
  stays within `skill_body_budget_tokens`, lowest-ranked skills trimmed first.
- `{{tool_1}}`, `{{tool_2}}`: the two top-ranked tools; `{{request_words}}`:
  up to four request tokens (today's example-filling logic, now reading the
  router output).
- Whole prompt capped at `prompt_budget_tokens`: tools fill first, then
  skills, lowest-ranked dropped first. The cap guards the 1.5B's prefill
  window; the bench header already prints prompt bytes and the estimate.
- Validation happens at `llm prompt set` time: unknown placeholder, missing
  `{{request}}` in layout, or a template over budget is rejected there, never
  at plan time.
- Deleted: the prompt literals in `agent_plan.rs:1138-1229`,
  `CONSOLE_PLAN_SYSTEM_INSTR` (remote path reads `planner.system` +
  `planner.schema`), `/etc/agentic/plan-prompt-extra.txt`,
  `CONSOLE_PLAN_LOCAL_MAX_TOOLS`, `AGENT_PLAN_CATALOG_FULL` toggle.

## 7. Live turn: mask coupling and retry

```
route(request) → RouteSet
   → assemble_prompt(RouteSet); mask = names(RouteSet) ∪ {"skill", "need_tool"}
   → plan → extract/parse → expand skills → taskgraph::plan   (unchanged)
   → coverage(RouteSet, plan)
        ok                        → execute / render as today
        need_tool | unresolvable  → if !retried: RouteSet' = route(request + sentinel words, k*widen); retry once
                                    else        → PlanDecision::NoRoute { considered }
```

- Mask: the restricted-position token set is built from the `RouteSet`
  (tool names, selected skill names after `skill `, and the sentinel). The
  mask-build fallback counters (`PLAN_CONSTRAIN_FALLBACK`) stay.
- Sentinel: `{"id": "...", "cmd": "need_tool:<words>"}` is always decodable
  and never executable. It is the model's standard way to say "none of these
  fit" instead of forcing a wrong tool.
- Live coverage: every step `cmd` first word resolves to a routed tool or
  `skill <routed-skill>`; no `need_tool` step present.
- Retry: once, with `k *= widen` and the sentinel's words appended to the
  routing query. Bounded by the same `CONSOLE_PLAN_LOCAL_MAX_TOKENS`; the
  existing spinner / Ctrl-C path covers the second prefill.
- Failure: `NoRoute { considered }` prints the considered candidates and
  scores; the console suggests `agent route "<request>"` and `agent tool add`.
- Bench: keeps the ground-truth `PLAN_BENCH_EXPECT` gate and adds verdict
  `routed-out` when an expected tool was absent from the first `RouteSet`
  (router miss) — distinct from `missing-tools` (planner chose wrong among
  offered tools). The two are reported separately.

## 8. Seeding and persistence

Compiled-in defaults + filesystem overlay, the layering the handbook and
`prompts.rs` already use.

- **Build:** `tools/build_agentic_bundle.py` walks `.agents/nexusai/`,
  validates every manifest, `SKILL.md` and template against the schemas in
  §4 (one shared JSON-schema-lite description in `tools/agentic_schema.json`
  that the Rust validator mirrors), and emits
  `target/<profile>/agentic_seed.bin`: length-prefixed `(path, bytes)`
  entries with a SHA-256 trailer. `build.rs` embeds it as bytes and pins the
  hash the way `MALI_CSFFW_SHA256` is pinned. Invoked from `make build`; CI
  runs it as a lint step. A bad manifest fails the build, not the boot.
- **Boot:** `agentic_seed::install()` after the FS mounts. For each entry:
  write `/etc/agentic/<path>` if absent, or if its line in the single marker
  file `/etc/agentic/.seed-shas` (`<sha256-hex> <relative path>` per line,
  sorted; one file because EFS2's 32-byte name cap rules out per-file
  sidecars) matches the on-disk file's hash (unmodified seed copy → refresh).
  A file whose marker line is missing or differs was edited by the operator
  and is left alone. On wipe-every-boot boards everything is absent so the seed
  fully populates; under the provisioned-HMAC key strategy operator edits
  survive reboot.
- **Runtime edits:** `agent tool add|edit|rm`, `agent skill add|edit|rm`,
  `llm prompt set|reset` remain the only write paths. Each re-validates with
  the Rust validator (same rules as the build step), rebuilds the router
  index, and drops the file's `.seed-shas` line (the file is operator-owned
  from then on).
- **Audit:** every write path emits an `agent_audit` event carrying the file
  path and SHA-256 — changing what the planner may call is a configuration
  change (UCF change-management control; cite in the module header).
- **Removal (no shims):** `agent_tools::TOOLS`, `ALIASES`,
  `plan_step_forbidden`, `render_catalog`, `render_catalog_filtered`,
  `STARTER_SKILLS` and their boot seeding, `/etc/agentic/plan-prompt-extra.txt`
  handling, `agent_tool_db` becomes the manifest loader for all tools (the
  16-tool limit rises to 128).

## 9. Testing and acceptance

Host (`cargo test --locked --target host-tuple --tests`; mounted in
`tests/kernel_unit_tests.rs` / `tests/real_modules.rs` as real modules):

- `agent_router`: BM25 against a fixture index; golden test that for all ten
  `PLAN_BENCH_CORPUS` requests every `PLAN_BENCH_EXPECT` tool is in the
  top-`k` with the default `router.json`. (Fails against today's filter.)
- Manifest, `SKILL.md`, `router.json` parsers/validators: valid; missing
  required; unknown key; over budget; bad `inject`; name ≠ directory.
- Template renderer: substitution; unknown placeholder rejected; budget trim
  order.
- Seed archive: Python pack → Rust unpack round trip on a fixture tree;
  sidecar/clobber rules (absent → write; seed-marked → refresh; edited → keep).
- Mask coupling: mask token set == `RouteSet` names ∪ sentinel, nothing else.
- Coverage: `need_tool` triggers exactly one retry; second failure yields
  `NoRoute` with the considered list.

QEMU (`make test-agent-workflows`, prompt-driven through `tools/qemu_harness`):

- Boot → `/etc/agentic` populated from the seed; `agent route "check the
  firewall and query the rag"` lists `fw_status` and `rag_query`;
  `agent tool add` followed by `agent route` shows the new tool;
  `llm prompt set planner.rules` with a bad placeholder is rejected.
- `agent plan bench` prints the `routed-out` column; CI asserts
  `routed-out == 0`. Planner reasoning verdicts are reported, not gated.

Board (manual, Orange Pi 5B): rerun `agent plan bench`; acceptance is
`routed-out = 0` and `missing-tools` strictly below today's 4/10. Record in
`docs/evidence/board/`.

Docs: `docs/architecture/agent-skills-and-routing.md` (format reference for
`.tool.json`, `SKILL.md`, templates, `router.json`, seed/overlay rules);
HANDBOOK operator section for `agent route`, `agent skill`, `llm prompt
planner.*`; `AGENTS.md` repository-layout entry for `.agents/nexusai/`.

## 10. Risks

- Prompt-budget trimming can drop a correct tool on long requests; the
  `agent route` CLI and the `routed-out` bench verdict make that visible.
- BM25 is lexical; paraphrases without shared tokens miss. Mitigation is
  authoring `examples[]`; the schema leaves room for an `embedding` field.
- `prompts.rs` encrypts with the vault key; template edits are lost on
  wipe-every-boot boards without the provisioned key — same as the chat
  prompt today, documented in HANDBOOK.
