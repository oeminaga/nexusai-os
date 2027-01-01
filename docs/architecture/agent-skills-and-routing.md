# Agent tools, skills and routing — data formats and operator guide

Audience: an operator or developer who wants to add a tool or a skill, tune
the planner prompt, or understand why the planner was (or was not) offered a
tool. Design spec:
`docs/superpowers/specs/2026-10-11-agent-router-skills-design.md`; build
plan: `docs/superpowers/plans/2026-10-11-agent-router-skills.md`.

## 1. What this is and why it exists

On 2026-10-11 the on-device plan author (`qwen2.5-1.5b-instruct-q4` on the
Orange Pi 5B) scored 1/10 on `agent plan bench`. Grammar-constrained decoding
worked; the failures were reasoning failures (a wrong tool among those
offered, an invented name, a repeated PLAN block). Two structural causes made
them more likely: the 1.5B was shown 42+ tools for every request, and skills
were barely visible to it. The redesign rests on two rules:

- **No hard-coding.** Prompts, tools, skills and knowledge are data under
  `.agents/nexusai/`, never Rust literals. The kernel parses, validates,
  ranks and renders them. It does not author any of them.
- **Standard patterns.** Tools are selected by retrieval (Okapi BM25 top-k).
  Tool manifests use the MCP/OpenAI-function style. Skills are `SKILL.md`
  files with YAML frontmatter. Templates use mustache-subset `{{name}}`
  placeholders. Defaults are compiled in and can be overridden by files on
  the device.

A **router** picks, for each request, which tools and skills the planner
sees. The plan grammar mask is built from that same set. A tool the prompt
did not offer therefore cannot be decoded either.

## 2. Pipeline: repository → image → device

```text
.agents/nexusai/                       (repo, host-editable)
  tools/<name>.json                    81 tool manifests
  skills/<name>/SKILL.md               60 skills (58 on-match, 2 `inject: never` `${param}` skills)
  prompts/planner/{system,schema,rules,example,layout}.md
  prompts/synthesis/{system_plain,system_gui,gate}.md   local script-synthesis system instructions + first-gate extractor
  prompts/synthesis/{gui_api,gui_templates,gui_example}.md   GUI-arm fragments; system_gui.md links them as {{gui_api}} / {{gui_templates}} / {{gui_example}}
  router.json
        │  tools/build_agentic_bundle.py  (validator + packer; `make lint-agentic`)
        ▼
$OUT_DIR/agentic_seed.bin              NXAS1 archive, sorted, SHA-256 trailer
        │  build.rs embeds it (include_bytes!); AGENTIC_SEED_SHA256 pins it
        ▼
kernel image ── boot: agentic_seed::install_all("/etc/agentic")
        │        nexusai: agentic seed written=W refreshed=R kept=K failed=F
        ▼
/etc/agentic/{tools/*.json, skills/*/SKILL.md, router.json, prompts/planner/*.md, prompts/synthesis/*.md, .seed-shas}
        │  agent_registry::load_from_fs  → BM25 index (agent_router)
        ▼
nexusai: agent registry 101 tools 60 skills
```

- A manifest that fails validation fails the **build**, not the boot. The
  packer applies the same rules as the on-device parsers
  (`agent_manifest.rs`, `frontmatter.rs`, `plan_template.rs`). The shared
  limits are in `tools/agentic_schema.json`.
- At boot, registry loading is all-or-nothing. If any file is malformed, the
  whole load is rejected (`nexusai: agent registry FAILED: <reason>` plus the
  file name), and every plan turn fails with a visible reason. A
  half-loaded catalog with tools silently missing is never served.
- `src/kernel/agent_tools.rs` is a façade over `agent_registry`. It keeps
  only the logic that is not data: the single argument sanitizer
  (`render_command`) and the deny-list renderer.
- The planner never sees `/opt/nxskills` (Markdown skills exported from the
  host). Moving them into this format is future work.
- `prompts/synthesis/system_gui.md` also carries the **template-params arm**
  (2026-10-28, "TEMPLATE PARAMS" section): for a GUI request that maps
  cleanly to a known template, the model may answer `template=<id>` on the
  first line plus one flat JSON object of slot overrides on the second
  instead of emitting code.  Both synthesis paths (local and remote) try
  `gui_templates::parse_llm_params` on the reply before code handling; on
  success the registry renders the skeleton (every slot value passes its
  validator, invalid → default) and the review trusts the body by
  recomputation (`console: review -> builtin gui template <id>: ok`).  The
  catalog in the prompt is generated from the `gui_templates::TEMPLATES`
  registry and pinned against it by a host test
  (`system_gui_prompt_catalog_matches_the_registry`).

## 3. File formats

### 3.1 Tool manifest — `tools/<name>.json`

```json
{
  "name": "fw_status",
  "description": "Firewall audit: enabled, default policy, rule count.",
  "parameters": {},
  "cli_template": "fw status",
  "tier": "advisory",
  "plan_step": true,
  "examples": ["check the firewall", "audit the firewall rules"],
  "tags": ["firewall", "security"],
  "aliases": ["firewall_status", "firewall", "fw"]
}
```

| Key | Required | Rule |
|---|---|---|
| `name` | yes | `^[a-z0-9][a-z0-9_-]{0,23}$`; must equal the file stem |
| `description` | yes | One line. It is shown to the planner and scored by the router. |
| `cli_template` | yes | One console command line: printable ASCII (0x20–0x7E) only, without `;` `\|` `&` `$` or a backtick. `{arg}` marks the single argument and appears at most once. |
| `tier` | yes | `advisory` \| `staged` \| `full` (prompt metadata only; authorization is decided on the rendered command at run time) |
| `parameters` | no | `{"<name>": {"type": "string", "required": true}}`. Must be non-empty exactly when `cli_template` contains `{arg}`. |
| `egress` | no | Default `false`. `true` = the tool sends data off the device (`web_search`, `weather`, `net_reach`, `vision`). The worked example then shows the generic argument `status` after it, never the request's words, so the prompt never demonstrates PHI egress. |
| `clause_arg` | no | Default `false`. `true` = when a plan omits this tool for a request clause that names it, clause completion may add the step with the operator's own clause as the argument (`rag_query`, `handbook_search`: "query the rag for X" is itself a usable query). Needs exactly one required parameter, `plan_step`, and no `egress`. The added step passes the same render and tier gates as a model-written one and is announced on the console. `vitals_sim` and `vitals_show` set it too (2026-12-22); for them the console first turns the clause into the short command (`vitals show nibp`) and adds nothing when any word is not understood. Two clauses may use one tool with different arguments. |
| `plan_step` | no | Default `true`. `false` means callable but never a plan step (for example `dag_*`). |
| `examples` | no | Sample requests. These are the strongest routing signal, so write the way operators actually ask. |
| `tags` | no | Extra routing words |
| `aliases` | no | Other names the model may use. `^[a-z0-9][a-z0-9_-]{0,31}$` (aliases never become file names). |

Unknown keys are rejected. A manifest is at most 2 KiB, and there are at most
128 manifests. Tool names, aliases and skill names share one namespace
(compared with `-` and `_` treated as equal), so a collision is a load error.

### 3.2 Skill package — `skills/<name>/SKILL.md`

````markdown
---
name: net-check
description: Check Wi-Fi then wired network status and report connectivity
examples:
  - check connectivity
  - is the network up
tags: [network, wifi]
inject: on-match
tier: staged
cost_tokens: 80
---
Run both checks; report link state before routes.

```json
{"name":"net-check","steps":[{"id":"wifi","cmd":"wifi_status"},{"id":"net","cmd":"net_status","needs":["wifi"]}]}
```
````

| Frontmatter key | Required | Rule |
|---|---|---|
| `name` | yes | Same alphabet and 24-character cap as tool names; must equal the directory name |
| `description` | yes | Shown as `skill NAME [p=<p> …] — description` when the skill is routed |
| `cost_tokens` | yes | Budget the author commits to: the body (est. bytes/4) must not exceed it, or the package is rejected rather than truncated |
| `inject` | no | `always` (pinned into every prompt, at most `max_always_skills`), `on-match` (default; competes in BM25), `never` (`agent skill run` only, never offered to the planner) |
| `tier` | no | Default `staged` |
| `examples`, `tags` | no | Routing signal, as for tools |
| `params` | no | `name: { type: string, required: false }`; values are substituted into `${name}` in the taskgraph. A plan passes them as `skill NAME k=v` (§3.2.1); the console as `agent skill run NAME k=v` (one-word values). The planner sees the skill line in invocation form, `skill rag-lookup topic=<topic> — …` (required params first) |

The body holds optional guidance paragraph(s), followed by **exactly one**
fenced `json` block holding the taskgraph (the former `.dag.json` content).
The guidance is injected under the skill line only while the total stays
within `skill_body_budget_tokens`. A package is at most 64 KiB. Every step
must be a registered tool: there are no `skill` steps and no nested `dag`, so
skill expansion stays one level deep. In a plan, the model invokes a skill
as `"cmd":"skill NAME"`.

#### 3.2.1 Plan-step parameter syntax

`"cmd":"skill NAME key=value …"` — the console's `agent skill run` form
(`agent_plan::parse_skill_invocation`). Tokens split on spaces; a token
with `=` starts a new `key=value` (split at its first `=`), and a token
without one appends to the current value, so
`skill rag-lookup topic=prostate cancer guidelines` passes
`topic = "prostate cancer guidelines"` (a later word cannot contain `=`).
At most 8 params. Values go through the same check as the console path:
printable ASCII ≤ 128 bytes with spaces, but no `"` `\` `{` `}` `;` `|` `&`
`$` or backtick. Expansion errors (bench verdict `skill-error`):

| Reason | Cause |
|---|---|
| `skill-needs-params` | a `${name}` placeholder was given no value |
| `skill-bad-invocation` | no NAME, a bare word right after NAME, a duplicate key, an empty or refused value, more than 8 params, or a key the taskgraph never references as `${key}` |

`rag-lookup` and `kg-explore` (one required param each) are `inject:
on-match` since this landed.

**Lenient heads** (board 2026-10-11, qwen2.5-1.5b wrote
`rag_lookup topic=…` for the routed `rag-lookup`): a step head that, with
`_` and `-` folded together, names exactly one registered skill is
rewritten to `skill <name> …` before coverage
(`agent_plan::canonical_step_cmd`); a dashed spelling of a registered tool
becomes its underscored name. Coverage still judges the route, and the
bench scores such a plan `pass-repaired`. Identifiers are therefore unique
under that folding (a load and `make lint-agentic` error otherwise).

**No-arg arity repair** (board 2026-10-21, Qwen2.5-0.5B wrote
`agent_workflow_scan key=run_a_threat_scan` for a no-arg tool): before
coverage, `agent_plan::drop_noarg_step_args` drops a trailing argument only
when the registry confirms that the head takes no argument. Unknown heads,
skills, sentinel steps and arg-taking tools are unchanged; the strict render
gate still rejects missing required arguments and every other invalid step.
The live turn announces the rewrite and the bench scores it `pass-repaired`.

Every repair pass also records a concrete note — `head 'rag_lookup
topic=…' -> 'skill rag-lookup topic=…'`, `dropped arg: 'agent_workflow_scan
key=…' -> 'agent_workflow_scan'`, `deep salvage: recovered N step(s)`,
`normalized: dropped self-needs edge on <id>`, `truncated: kept first 6 of
N steps` — so the console line and the bench per-task verdict say WHAT was
fixed, not only THAT a repair fired (bounded: 4 notes x 96 chars, operator
request 2026-10-23).

#### 3.2.2 Deployed workflow files — `nxworkflow/1` (2026-12-06)

A developer outside the kernel team ships a skill as ONE JSON file (YAML on
the host, converted by `tools/nxdev.py`); guide
`docs/development/workflows.md`, design
`docs/superpowers/specs/2026-12-06-workflow-file-design.md`.

- `src/kernel/workflow_file.rs` (pure leaf) parses the file with stable
  refusal codes `WF01`..`WF12` and renders it to the `SKILL.md` form above.
  `agent_registry::install_workflow` stores it through the ordinary skill
  path, so there is one catalog, one router index and one audit trail.
- The stored package carries three extra frontmatter keys: `version`,
  `publisher` (a label; every listing prints `(unverified)`) and
  `origin: workflow`. `parse_skill` reads them; the seed validator
  (`tools/build_agentic_bundle.py`) refuses them, so a seed skill never
  carries them, and `agent skill add|edit|save` refuses a `SKILL.md` that
  declares `origin`.
- Install rules (`Registry::workflow_install_check`): every step names a
  registered tool by its canonical name; the workflow's name may replace
  only another installed workflow (an upgrade) and otherwise must be free
  under the `-`/`_` folding. The console also refuses the compiled-in
  workflow names, `all`, and a console-saved YAML workflow's name.
- `agent skill save|rm` refuse an installed workflow, and `agent tool rm`
  refuses a tool one depends on. A missing step tool never fails the boot
  load; the run fails at that step.
- Console: `agent workflow install <path>|remove <name>` (operator-only,
  Staged tier), `list`, `show <name>`, `run <name> [k=v …]` (runs through
  `agent skill run`, so the Full tier applies).
- Inputs are all required strings; `inject: always` is refused; steps may
  not be `skill` or `dag` calls; `needs` names earlier steps only.
- Host mirror `tools/nxworkflow.py`; both sides read
  `tests/fixtures/workflow/`. Gates: host tests `workflow_*`, `make
  test-nxdev`, `make test-workflow-deploy`.

### 3.3 Planner templates — `prompts/planner/*.md`

The planner prompt is assembled from five templates. On the device they live
in the encrypted `prompts.rs` store under the keys `planner.system`,
`planner.schema`, `planner.rules`, `planner.example` and `planner.layout`.
When no override exists, the compiled-in seed text is used.

| Key | Purpose | Allowed placeholders |
|---|---|---|
| `planner.system` | Identity and the ANSWER/PLAN protocol | none |
| `planner.schema` | PLAN JSON schema and step rules | none |
| `planner.rules` | Operator rules, including the `need_tool:` escape hatch (§5) | none |
| `planner.example` | Worked example built from this request's top tools; **omitted on a zero-hit widened route** (no tool scored at all — its `{{tool_1}}`/`{{tool_2}}` would be the registry's alphabetical head, and the planner copies the example verbatim; board 2026-10-25). `planner.schema` alone carries the manifest shape then. | `{{tool_1}}` `{{tool_2}}` `{{tool_1_cmd}}` `{{tool_2_cmd}}` `{{request_words}}` |
| `planner.layout` | Section order | `{{system}}` `{{schema}}` `{{rules}}` `{{example}}` `{{tools}}` `{{skills}}` `{{request}}` |

- Placeholders take only the `{{identifier}}` form. There are no sections,
  loops or logic. Any other `{{…}}` in a template is rejected, including a
  placeholder that is valid in a different template.
- The layout must contain `{{tools}}` and `{{request}}`, a literal `Tools:`
  line, and a literal `Request:` line. Every per-request placeholder
  (`{{tools}}`, `{{skills}}`, `{{example}}`, `{{request}}`) must sit **below**
  `Tools:`, and `{{request}}` must sit below `Request:`. This keeps
  everything above `Tools:` byte-identical on every turn, which the KV
  prefix cache and the boot prewarm depend on.
- The warm-prefix KV cache this byte-stability enables is itself persisted
  to disk (`/etc/agentic/kv-snapshot.bin`, 2026-10-12) so the cold-boot
  prefill cost is paid once across reboots, not once per boot: `agent plan
  warm` tries a restore before it forwards the prefix, and persists the
  freshly-warmed snapshot after a successful warm. There is a single slot
  — one file, overwritten each persist — so only the most recently warmed
  model/prompt pairing is ever on disk. A restore is accepted only when
  the model (`model_card_hash`), the manifest path, the active compute
  backend tag (NPU int8 vs CPU f32 — a snapshot computed on one backend is
  not valid K/V for the other), and the exact stable-prefix token ids all
  still match; any change invalidates it. A corrupted, truncated, or
  mismatched file is discarded silently and the warm falls back to a full
  recompute — never a hard failure, and never something that can block
  boot.
- Validation runs at `llm prompt set` time (`llm prompt: rejected <key>:
  <reason>`), never at plan time. A set is also refused when the five
  templates together no longer leave room for `router.json`'s `min_hits`
  tools within `prompt_budget_tokens`. A stored override that a later,
  stricter validator rejects is ignored in favour of the seed text.
- The seed also writes the templates to `/etc/agentic/prompts/planner/*.md`
  for reference, but **editing those files has no effect**. Overrides go
  through `llm prompt set` (validated, encrypted, audited). Overrides need an
  initialized vault (`vault-uninit` otherwise). On a board that wipes its
  filesystem every boot, they last until reboot unless the provisioned-HMAC
  FS key strategy is in use.

Budget order, from first kept to first dropped: fixed sections → tool lines
→ skill lines → skill guidance bodies. Within each tier the lowest-ranked
item is dropped first. The whole prompt stays within
`prompt_budget_tokens` (est. bytes/4).

### 3.4 Router parameters — `router.json`

```json
{ "k": 8, "widen": 2, "min_hits": 2, "score_floor": 0.5,
  "bm25_k1": 1.2, "bm25_b": 0.75, "max_always_skills": 2,
  "prompt_budget_tokens": 1800, "skill_body_budget_tokens": 400,
  "stopwords": ["the", "a", "and", "check", "status", "..."] }
```

| Field | Range | Meaning |
|---|---|---|
| `k` | 1..=32 | Top-k candidates (tools + on-match skills) offered to the planner |
| `widen` | 1..=4 | `k` multiplier for the one retry after `need_tool` or an unresolvable step |
| `min_hits` | 1..=`k` | If fewer candidates clear the floor, the full candidate list is offered (`widened=true`) |
| `score_floor` | 0..=100 | Minimum BM25 score for a candidate to count |
| `bm25_k1`, `bm25_b` | 0..=3, 0..=1 | Okapi BM25 parameters |
| `max_always_skills` | 0..=8 | Cap on `inject: always` skills pinned into every prompt |
| `prompt_budget_tokens` | 64..=8192 | Whole-prompt cap (est. bytes/4); guards the 1.5B prefill window |
| `skill_body_budget_tokens` | 64..=8192 | Cap on injected skill guidance |
| `stopwords` | list | Words dropped from both requests and documents. Changing them rebuilds the index. |

**Direct route (2026-11-02).** Before any of this, an interactive console
request that names exactly one tool completely runs that tool as a one-step
plan with no planner and no summary (`Index::sole_full_match`,
`agent_registry::direct_tool_name`). "Completely" means a single clause, every
non-stopword term found in that tool's manifest, and no other tool or skill
sharing any of them. The tool must also be a plan-step tool that takes no
required argument and sends nothing off the device. The case it fixes is
"check cpu": `check` is a stopword, so `cpu` matched only `htop_snapshot`, one
hit fell short of `min_hits`, the route widened to the whole catalog, and the
planner added the journal, llm-health and storage. Anything less certain goes
to the planner unchanged. `agent plan bench` never takes the direct route: when a
model is loaded the bench suspends `plan-direct` for its run
(`PlanDirectBenchGuard`, 2026-11-23), because it measures the model —
before that, the shipped `direct=on` default let the bench pass without an
inference and the author gate went vacuous. A golden host test asserts that
no bench request routes direct. To keep a request from routing direct, add
its word to a second
manifest or drop it from the tool's examples and tags.

**Router-first plans (2026-11-19, `agent plan-direct on|off`, default on).**
A multi-part request is settled without a model when the router settles
every clause: the clause opens with one of `router.json`'s `report_terms`
("summarize what you find" - a summary is generated after the plan runs), or
its top candidate is a tool that contains every term of the clause (a
`clause_arg` tool needs `min_hits` of its own words instead, the rest of the
clause being its argument). The kernel then writes the plan from those tools
in the order asked (`Index::direct_plan`, `agent_registry::direct_plan_steps`)
and prints `console: planned from the request (no model): ...`. One clause
that is not settled - a skill ranks first, only some words match, the tool
is off-device or needs an argument the clause cannot supply - sends the
whole request to the planner model as before. `tools/plan_bench_mac.sh`
runs `agent plan bench` on a Mac under QEMU to judge planner changes
without a flash.

**Room for tools is small; skills are free (2026-11-20).** The budget cannot
grow past the context window minus the plan output budget (3072 - 1024 on
board images), and at 1900 the 70-tool catalog leaves about 200 B, the
minimum the test accepts. A new tool therefore costs a line every widened
prompt carries; a new skill costs nothing there (skill lines are dropped
first). Grow coverage with skills over existing tools, and add a tool only
when no existing one reads that state. A new skill still competes in the
top-`k` route of requests the model plans, so re-run the plan bench after
adding skills (two skills had to be withdrawn for that reason).

`prompt_budget_tokens` is sized by the widened worst case: every
plan-step tool line and a 512 B request must fit with at least 200 B to
spare, measured without the skills section
(`agentv2_catalog_fits_prompt_budget`). The shipped value is 1800
(2026-10-11, 15-skill seed plus operator policies). On a widened route,
skill lines are best-effort: they fill whatever headroom the tool lines
leave and are dropped first (lowest-ranked first), then bodies fill the
rest. Keeping the budget at 1800 leaves reply room in the 2048-token
planner context (the reply is capped at 384). Grow the catalog with that
window in mind. Whatever is dropped for budget is also dropped from the
grammar mask and the coverage check (§5).

All fields are required, and unknown keys are rejected. The router
tokenizes by lowercasing ASCII, splitting on non-alphanumerics, dropping
stopwords and stripping a trailing `ing` or `s`. A candidate's document is
`name + description + examples + tags + aliases`.

There is no console verb for `router.json` yet. To change it, edit
`.agents/nexusai/router.json`, run `make lint-agentic` and rebuild.
`agent_registry::set_config` (validated, audited, marker-dropping) is the
write path a future verb will use.

## 4. Seed overlay and `.seed-shas`

Defaults are compiled in and overlaid with the files on the device. Operator
edits are never overwritten.

- `/etc/agentic/.seed-shas` is **one** file containing one
  `<64-hex sha256> <relative path>` line per seeded file, sorted by path.
  Per-file `<file>.seed-sha` sidecars from the first design cannot exist on
  EFS2: every path component is capped at 32 bytes, and
  `agent_workflow_firewall.json` plus a 9-byte suffix would need 38.
- At boot, for each seed entry: if the file is **absent**, it is written
  (`written`). If its marker line matches the on-disk bytes (an unmodified
  older seed copy), it is replaced by the newer seed (`refreshed`). If the
  marker line is missing or does not match, the file is an operator edit and
  is **kept** (`kept`). A malformed marker line is dropped, so a corrupt
  marker can only ever protect a file, never cause it to be overwritten.
- Every registry write (`agent tool|skill add|edit|save`, and
  `set_config` for `router.json`) removes the file's marker line **before**
  touching the file (`rm` tombstones it instead; see below). All of these
  verbs need `staged` or `full` autonomy. From then on the file is
  operator-owned. Editing a
  file under `/etc/agentic` with the generic file commands bypasses
  validation and audit. The edit is still kept at boot because its marker
  line no longer matches, but a malformed edit fails the next registry load.
- **Removing a seeded tool or skill sticks across reboots.** `agent
  tool|skill rm` replaces the file's marker line with `tombstone <relative
  path>` before deleting it. At boot a tombstoned entry is neither read nor
  written (counted as `kept`). `agent tool|skill add` of the same name
  clears the tombstone, and the file is operator-owned from then on. On a
  board that wipes its filesystem every boot the tombstone is wiped too, so
  there the seed comes back; to retire a built-in everywhere, delete it from
  `.agents/nexusai/` and rebuild.
- **An unreadable `.seed-shas` blocks `agent tool|skill` writes**
  (`agent tool: error: seed marker file unreadable`). A write cannot proceed
  as if a marker were gone when it cannot read the markers. To recover,
  delete `/etc/agentic/.seed-shas` (`rm /etc/agentic/.seed-shas`). Every
  seeded file is then unmarked and kept as an operator edit until it is
  removed or the filesystem is wiped.
- On boards that wipe the filesystem every boot, everything is absent at
  boot, so the seed fully repopulates `/etc/agentic` and console edits last
  until reboot. With the provisioned-HMAC FS key strategy, edits survive
  reboot.

### 4.1 File names and the EFS2 32-byte limit

EFS2 caps each path component at 32 bytes (`fs.rs MAX_NAME_LEN`). That is
why tool, skill and parameter names are capped at **24 characters**: 24 +
`.json` = 29 bytes, which leaves headroom. Tool manifests are
`tools/<name>.json` (not `.tool.json`, which produced 33-byte names that the
device FS refused). Aliases never become file names, so they keep the
32-character limit.

## 5. Live turn: route → plan → coverage → retry

```text
route(request) → RouteSet
   → assemble_prompt(RouteSet); mask = names(RouteSet) ∪ {"skill", "need_tool"}
   → plan → extract/parse → expand skills → taskgraph::plan
   → coverage(RouteSet, plan)
        ok                        → execute / render
        need_tool | unresolvable  → if !retried: RouteSet' = route(request + sentinel words, k*widen); retry once
                                    else        → NoRoute { considered }
```

- **Mask coupling.** The grammar mask admits only the tool names and
  `skill <name>` entries the prompt actually **shows**, plus the
  `need_tool` sentinel. `assemble_plan_prompt` returns the route trimmed
  to the lines the budget rendered, and that trimmed set is both published
  for the mask and used for coverage. A candidate (including a pinned
  `inject: always` skill) that was dropped for budget therefore cannot be
  decoded. The prompt and the decoder agree on what may be called.
- **Sentinel.** `{"id":"…","cmd":"need_tool: <words>"}` can always be decoded
  and can never be executed. The seeded `planner.rules` tells the model to
  emit it when no listed tool fits part of the request, so it does not
  force a wrong tool or invent a name.
- **Retry.** Exactly one retry, with `k × widen` and the sentinel's words
  appended to the routing query. It runs under the same token cap and the
  same Ctrl-C path. Before the second inference the console prints
  `console: plan retry (widened to k=<k×widen>) — need_tool <words>` (or
  `— unresolved <head>`); the bench appends ` retried` to that task's line.
- **NoRoute.** The console prints `agent: no suitable tool among N
  considered: name(score) … — try: agent route "<request>" | agent tool add
  <name> <json>`.
- **Invalid templates.** If a stored template is unusable, the turn fails
  with `console: plan failed (planner unavailable: planner template
  invalid)` and `console: hint -> llm prompt reset planner.<key>`.

### Requests that name a document (2026-12-29)

A sentence that names one PDF, HTML, `.docx` or `.pptx` file or one `https://`
address does not go through
the router or the planner. `kernel/doc_ask.rs` picks `doc_text`, `doc_find`,
`doc_tables` or `doc_info` from the words (`assets/agent/document_words.txt`) and
takes the file name as typed. A request for more than reading (save, compare,
translate), or for two files is left to the planner. The tier check
and the package policy apply as for any step.

## 6. Bench

`agent plan bench` keeps the ground-truth expectation gate and reports
failures by class.

The corpus is data since 2026-12-06 (`kernel/plan_bench_corpus.rs`, a pure
leaf): the shipped default is `assets/plan_bench.conf`, 100 requests, one
per line:

```text
<level> <severity> <use-case> <expect> <request ...>
essential critical security agent_workflow_scan,agent_status run a threat scan then show agent status
```

- **Level** `essential` | `normal` | `comprehensive` (10 / 30 / 100 in the
  default).  A run covers its level and the ones before it.  `essential`, the
  default, is the ten requests every earlier score was measured on; they are
  never reordered or reworded.
- **Severity** `routine` | `important` | `critical`: the cost of a wrong
  plan (a missed step on a `critical` request hides a security,
  storage-fault or clinical signal).
- **Use case** a free label; the default uses `health`, `network`,
  `security`, `storage`, `models`, `knowledge`, `medical`, `agent`,
  `incident`.
- **Expect** tools a correct plan invokes: `,` = all of, `/` = any of.

`agent plan bench [level] [severity] [use-case]` narrows a sweep; runs larger
than the essential ten add `by use-case` and `by severity` score lines.  A
narrowed sweep prints no gate verdict; the gate is 80% of a whole level.
Every default request is a read-only check, a RAG/handbook query or a
built-in audit workflow, so `run` stays safe.

Editing on the device (operator copy `/etc/agentic/plan_bench.conf`, kernel-
written, each edit one `agentic/plan_bench` CONFIG_CHANGE audit row; refused
from an agent, since an author must not rewrite the test it is graded by):

```text
agent plan bench list [level] [severity] [use-case]
agent plan bench add <level> <severity> <use-case> <expect> <request...>
agent plan bench remove <n>
agent plan bench load <path>      # replace the corpus with an uploaded file
agent plan bench reset            # back to the shipped default
```

An edit is validated first (line format `PB01`..`PB09`, every expected tool a
registered canonical name) and nothing is written on a refusal.  The file is
deliberately not under `.agents/nexusai/`, so a benchmark edit never stales
the KV seed.  Host tests hold every default request to the router
(`bench_expectations_are_all_routed_in_top_k`,
`clause_tools_cover_every_bench_expectation`): when you add one to the
default, word each action so its tool survives the whole-request route.

```text
agent: plan bench pass P/R routed-out X missing-tools Y tools-denied Z malformed M no-route Q clause-assisted C
```

- `routed-out`: an expected tool was absent from the **first** route. This
  is a router miss: fix the manifest's `examples`/`tags`, or `router.json`.
- `missing-tools`: the planner chose a wrong tool among the ones offered.
- `tools-denied`: a step named a tool that was not offered or not
  registered.
- `malformed`: no parseable PLAN.

### 6.1 Whole-turn run (`agent plan bench [n] run`, 2026-11-21)

The lines above judge the plan and stop. With `run`, every plan that passes
is also executed through the live turn's own path (render gate, per-step
authorization, dependency order, summary), so the steps really run, under
the current autonomy mode, and are journaled like an operator's turn:

```text
agent:   run -> ran (steps ok 2 failed 0 skipped 0, summary ok)
agent: plan bench run complete C/T not-planned N aborted A step-failed F summary-missing M summary-cut K summary-suspect S — steps ok X failed Y skipped Z
```

- `ran`: every step passed and the summary, when one is produced, ended on
  a sentence. `agent plan-synthesis off` counts as `ran` (`summary off`),
  and so does a request that is not a question (`summary not-needed`).
- `step-failed`: a step failed, or was skipped because a step it `needs`
  failed. Typical cause: the tool's tier is above the autonomy mode
  (`sshd_status` is `full`, so corpus item 7 fails under `staged`).
- `summary-missing`: no summary came back, or its text was dropped
  (`summary rejected`, rules in `plan_summary::check`).
- `summary-suspect` is a note, not a verdict: all steps passed, yet the
  summary says `failed`, `skipped`, `did not run`, `not executed` or
  `no output` and no step output contains that word. Read the summary.
- `not-planned`: the plan verdict was not a pass, so nothing ran.

Two rules the run mode depends on, both true for every plan and `dag` run:

- A step fails when its command reports a failure, not only when its
  `expect` text is absent.
- A built-in workflow step (`agent_workflow_*`) runs inside the step and
  prints what it journaled (`agent: agent-workflow-threat-scan success:
  dirs=9 files=41 ... findings=0`). At the console prompt the same verb
  still queues a background job. Before this, the step was marked done as
  soon as the job was queued and the summary had no findings to read.

Without a local model the bench still runs when `agent plan-direct` is on:
requests the router plans alone are planned and run, the others fail as
`infer-fail`. With a model loaded the router-first path is suspended for
the run, so every corpus request is an inference.
- `no-route`: the widened retry still found nothing.
- `clause-assisted`: tasks scored `pass-clause` — the request-clause router
  added a step or replaced an unusable reply. They are excluded from `P` and
  from the >=8/10 gate, so the fallback cannot mask a weak planner.

The counters are failure classes, not a partition of `R`. A routed-out task
is also counted under its planner verdict. The acceptance target for the
router is `routed-out 0`. The host golden test checks this for all ten
`PLAN_BENCH_CORPUS` requests without a model.

## 7. Audit

Every change that reaches the disk emits one `CONFIG_CHANGE`/`SUCCESS` row,
because what the planner may call is configuration (UCF change-management;
SOC 2 CC8.1, ISO 27001 A.8.32):

| Write path | Resource |
|---|---|
| `agent tool add\|edit\|rm` | `agentic/tools` |
| `agent skill add\|edit\|save\|rm` | `agentic/skills` |
| `router.json` writes (`agent_registry::set_config`; no console verb yet) | `agentic/router` |
| `llm prompt set\|reset planner.*` | `agentic/prompts` |

`data_hash` is the first four bytes (big-endian) of the SHA-256 of the
persisted content. For a removal or a template reset it is the SHA-256 of the
name. Refused registry writes persist nothing and log no row; the console
records them as failed agent actions. Refused `planner.*` sets are logged
as `FAILURE` rows under `agentic/prompts`.

## 8. Recipes

### Add a tool at the console (no rebuild)

```text
agent tool add disk_usage {"name":"disk_usage","description":"Show filesystem disk usage","cli_template":"storage status","tier":"advisory","examples":["how full is the disk","disk usage"]}
agent route "how full is the disk"          # disk_usage should rank first
agent tool show disk_usage
agent tool edit disk_usage {...}            # replace (requires an existing tool)
agent tool rm disk_usage
```

`add` refuses an existing name and `edit` requires one, so a typo never
silently creates or overwrites a tool. Both need `staged` or `full`
autonomy. The tool can be routed immediately because the index is rebuilt
on every write.

### Add a skill at the console (no rebuild)

`SKILL.md` spans multiple lines, so the verbs read it from a file. Copy it to
the device over SFTP, or write it with the console file commands. Then:

```text
agent skill add disk-check /tmp/SKILL.md    # create; edit = replace; save = either
agent skill show disk-check
agent route "check the disk and the sd card" # the skill line appears when it scores
agent skill run disk-check
agent skill rm disk-check
```

### Make it permanent (ships in the image)

1. Add `.agents/nexusai/tools/<name>.json` or
   `.agents/nexusai/skills/<name>/SKILL.md`.
2. Run `make lint-agentic`. It validates without building and prints
   `agentic bundle: N entries OK` or one `path: message` line per error.
3. Rebuild. Existing devices pick up the new file at the next boot, and an
   unmodified older seed copy is refreshed.

### Tune the planner prompt

```text
llm prompt show planner.rules
llm prompt set planner.rules --from-file /tmp/rules.md   # or inline text
agent plan prompt check the firewall                     # the prompt exactly as sent
agent plan bench                                         # re-measure
llm prompt reset planner.rules                           # back to the seed text
```

### Pin the seed for a release

`build.rs` warns `agentic seed UNPINNED (sha256=<hex>)` until the archive
hash is pinned. Packing is deterministic (sorted paths, no timestamps), so
the hash is reproducible:

```bash
python3 tools/build_agentic_bundle.py --source .agents/nexusai --output /tmp/agentic_seed.bin
shasum -a 256 /tmp/agentic_seed.bin        # or copy <hex> from the build warning
AGENTIC_SEED_SHA256=<hex> make build KERNEL_PROFILE=release
```

When `AGENTIC_SEED_SHA256` is set, the build fails if the packed archive
does not match (`agentic seed hash X != pinned Y`). Any edit under
`.agents/nexusai/` therefore requires re-pinning, which is a deliberate
change-control step.

## 9. Removed (2026-10-11)

| Gone | Replacement |
|---|---|
| `agent plan-catalog full\|filtered` toggle | The router; `router.json` `k` is the knob |
| `/etc/agentic/plan-prompt-extra.txt` operator-rules overlay | `llm prompt set planner.rules` |
| `agent tool add` record schema (`template`, `desc`, `takes_arg`) and `/etc/agentic/tools/<name>.tool` | The §3.1 manifest schema, `tools/<name>.json` |
| `agent skill add\|edit <name> <manifest-json>`, `.dag.json` skill files, the compiled `STARTER_SKILLS` | `agent skill add\|edit\|save <name> <path-to-SKILL.md>`, §3.2 packages |
| Compiled `TOOLS`/`ALIASES` tables and planner prompt literals | `.agents/nexusai/` data |

## 10. Tests

- Host: `cargo test --locked --target host-tuple --tests`. This runs the
  parser/validator, BM25 and golden-route tests, template and budget tests,
  seed round-trip and overlay tests, mask coupling, retry/NoRoute, and the
  registry write-path and audit tests (`tests/real_modules.rs`
  `agent_registry_fs_tests`).
- `make lint-agentic`: validates the data tree. CI runs it as a lint step.
- `make test-agent-route` (QEMU, part of `test-qemu-ci`): checks the
  boot-time seed and registry, that `agent route` selects `fw_status` and
  `rag_query` without widening, that a console-added tool is scored and
  routed immediately, and that a template with a disallowed placeholder is
  rejected when set. The QEMU image has no model, so the planner half of
  `agent plan bench` is a board measurement.
- `make test-agent-plan-run` (QEMU): `agent plan bench <n> run` on requests
  the router plans alone: the workflow step runs in the turn and prints its
  findings, a missing summary is reported, and a step the autonomy mode
  denies fails the run.
