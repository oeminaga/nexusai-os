# Deployable workflow file — design

Date: 2026-12-06. Status: approved by the owner 2026-12-06, then corrected the
same day after a code check (section 13 lists the corrections). Nothing here
is built.

## 1. Intent

Developers and providers outside the kernel team should be able to write an
agentic workflow as one file on their own machine, check it there, deploy it
to a NexusAI device over SSH, and run it — without rebuilding or reflashing
the OS. Drivers (`nxdev driver push`) and Wasm apps (`nxdev app push`) have
this path today; workflows do not.

The owner's decisions so far (2026-12-06):

- The deliverable is a **file format** that can be deployed and executed.
- Authors may write **JSON or YAML**.
- The device reads **JSON only**; the host tool converts YAML to JSON
  (approach 1 below).

## 2. What exists today

- A skill is `skills/<name>/SKILL.md`: YAML-like frontmatter plus exactly one
  fenced JSON taskgraph (steps with `id`, `cmd`, `needs`; `${param}`
  substitution). Parsed by `agent_manifest::parse_skill`, stored and audited
  by `agent_registry::write_skill` / `remove_skill` under `/etc/agentic`,
  loaded at boot, ranked by the router, run with `agent skill run NAME k=v`
  or as a plan step `skill NAME k=v`. Reference:
  `docs/architecture/agent-skills-and-routing.md` §3.2.
- Every step must be a registered tool. A tool's `tier` is prompt metadata;
  authorization is decided on the rendered command at run time.
- `agent workflow run <name>` already exists for the compiled-in workflows
  (`firewall`, `scan`, `triage`, `log`) and for console-saved flat YAML
  command lists in `/etc/agentic/clawflows/custom/*.yaml`, read by a
  deliberately partial YAML reader in `cli.rs`.
- `tools/nxdev.py` deploys tools, apps and drivers over SSH/SFTP. It has no
  workflow command. `tools/build_agentic_bundle.py` validates the in-repo
  seed only.

## 3. Goals

1. One documented file, `<name>.workflow.json` (or `.workflow.yaml` on the
   host), that fully describes a workflow.
2. Host commands to scaffold, check, deploy, run, list and remove it.
3. Device verbs to install, list, inspect, run and remove it; installs are
   audited and survive reboot.
4. An installed workflow is a first-class skill: runnable by name and
   offered to the planner by the router.
5. Host check and device parser agree, held together by shared fixtures.

## 4. Non-goals (this version)

- Signing, publisher certificates, a public catalog (planned second step,
  reusing the NSMF scheme drivers and apps use).
- Schedules and event triggers.
- A workflow shipping its own tool manifests, Python or Wasm steps.
- Nested workflows, loops, conditionals. The taskgraph stays a one-level DAG.
- A no-code authoring screen on the device.
- Replacing or migrating the console-saved YAML workflows.

## 5. Anti-goals

- A workflow must never be a way to gain authority. It can only call tools
  already registered on the device, and each rendered command passes the
  same run-time authorization as when an operator types it.
- No YAML parser in the kernel.
- No second registry. An installed workflow lives in the existing skill
  store; there is one catalog, one router index, one audit trail.
- No edits under `.agents/nexusai/` (that would stale the KV seed).
- The agent must not be able to install or remove a workflow on its own.

## 6. Approaches considered

1. **JSON on the device, YAML or JSON on the host (chosen).** The host tool
   validates and converts; the kernel gains one small pure parser that maps
   the JSON file onto the existing `SkillPackage`. Smallest new attack
   surface, reuses the validated skill path end to end.
2. **Device parses JSON and YAML.** Files can be copied by hand in either
   form, but it needs a real YAML parser in a `no_std` medical kernel and two
   parsers that must agree forever. Rejected.
3. **Extend the console YAML workflows.** Least work, but that format is a
   flat command list on a partial parser: no dependencies, no inputs, no
   routing. Rejected.

## 7. The file

Canonical form (what the device stores and reads):

```json
{
  "format": "nxworkflow/1",
  "name": "ward-morning-check",
  "version": "1.0.0",
  "publisher": "acme-medical",
  "description": "Morning device check before clinic hours",
  "examples": ["run the ward morning check"],
  "tags": ["daily", "ward"],
  "tier": "advisory",
  "inputs": { "topic": { "type": "string" } },
  "guidance": "Read-only sweep; report storage before network.",
  "steps": [
    { "id": "os", "cmd": "status" },
    { "id": "storage", "cmd": "storage_status", "needs": ["os"] },
    { "id": "note", "cmd": "agent_journal", "needs": ["storage"] }
  ]
}
```

The YAML form is the same tree written as YAML.

| Key | Required | Rule |
|---|---|---|
| `format` | yes | Exactly `nxworkflow/1`. Anything else is refused. |
| `name` | yes | Skill-name alphabet, at most 24 characters; equals the file stem before `.workflow.json`. Shares the tool/skill namespace (`-` and `_` folded). |
| `version` | yes | `MAJOR.MINOR.PATCH`, digits only. Informational: shown by `list`/`info` and in the audit row. |
| `publisher` | yes | Same alphabet as `name`. Unverified until signing lands; every listing labels it `unverified`. |
| `description` | yes | One line. Shown to the planner and scored by the router. |
| `steps` | yes | Non-empty. Each step: `id`, `cmd` (a registered tool name, optionally followed by its one argument, which may contain `${input}`), optional `needs` (ids of earlier steps). Same rules as the skill taskgraph. |
| `examples`, `tags` | no | Routing signal, as for skills. |
| `tier` | no | Default `staged`. Prompt metadata only. |
| `inputs` | no | Skill `params`, string type only. Every input is required and must be referenced as `${name}` by at least one step; every `${name}` must be a declared input. No optional inputs or defaults in v1 (the executor fails on any unresolved placeholder). At most 8. Values follow the existing skill rule: printable ASCII, at most 128 bytes, none of `" \ { } ; \| & $ < >` or a backtick. |
| `guidance` | no | The skill body text shown to the planner when budget allows. |
| `inject` | no | `on-match` (default) or `never`. `always` is refused for an installed workflow. |

Unknown keys are refused. The file is at most 64 KiB (the skill package cap).
`cost_tokens` is not an author field: the device computes it from `guidance`.

## 8. Device side

- **Pure parser** `agent_manifest::parse_workflow(file_stem, json) ->
  Result<WorkflowFile, ManifestError>` with stable error codes, and
  `WorkflowFile::to_skill_markdown()` which renders the equivalent
  `SKILL.md` text. The rendered text must pass the unchanged `parse_skill`.
- **Skill frontmatter gains three optional keys**: `version`, `publisher`,
  `origin` (`workflow` for an installed file; absent = seed or console
  skill), with matching new fields on `SkillPackage`. They carry the
  metadata through the one existing store. `parse_skill` already ignores
  keys it does not know, so old kernels' data is unaffected. The host seed
  validator (`tools/build_agentic_bundle.py`, `agentic_schema.json`) keeps
  refusing these keys: seed skills never carry them.
- **Round-trip rule**: the frontmatter reader splits inline lists on `,`
  and strips only outer quotes, so `description`, `examples`, `tags` and
  `guidance` are restricted to what renders and re-parses identically
  (single-line `description`; `examples` rendered as a block list; no `,`
  in a tag; `guidance` must not contain a code fence). `parse_workflow`
  refuses a file that would not round-trip; a host test proves
  `parse_skill(to_skill_markdown(w))` equals `w` for every accepted fixture.
- **The skill verbs respect `origin`**: `agent skill add|edit|save|rm`
  refuse a skill whose stored `origin` is `workflow` (the message names the
  workflow verb), and refuse markdown that declares `origin` itself, so the
  label cannot be forged or silently overwritten.
- **Install** = parse, check every step names a registered tool, refuse a
  name already taken by anything that is not an installed workflow (a tool,
  an alias, any other skill, a compiled-in workflow, the word `all`, or a
  console-saved YAML workflow), then `agent_registry::write_skill`.
  Re-installing the same name replaces it only when the stored `origin` is
  `workflow`. Boot restore is the existing registry
  load; nothing new runs at boot.
- **Console verbs** (my call on the names; the existing `agent workflow`
  verbs keep working):
  - `agent workflow install <path>` — a JSON file on EFS2; the workflow
    name comes from the file's `name` key, not from the path.
  - `agent workflow remove <name>` — only `origin: workflow` skills.
  - `agent workflow list` — adds installed workflows (name, version,
    publisher `unverified`, step count) to what it prints today.
  - `agent workflow show <name>` — the existing verb, extended: for an
    installed workflow it prints the metadata and the steps.
  - `agent workflow run <name> [k=v …]` — the existing resolution order is
    kept (console-saved YAML, then compiled-in) and installed workflows are
    tried last; install-time name refusal means the three sets never
    overlap. `k=v` is parsed only for an installed workflow, which runs
    through the skill executor exactly as `agent skill run` does, including
    its autonomy-tier requirement (Full today) — a workflow run is never
    easier to authorize than the same skill run.
  - `agent workflow edit|create|update|modify` are unchanged and refuse an
    installed workflow's name.
- **Authority**: `install` and `remove` are human-only: they carry their
  own `script_origin_is_agent()` refusal (the skill verbs have none today),
  tested with `fault as-agent`. A signed-in SSH session is human origin, so
  `nxdev workflow push` is allowed, as `nxdev driver push` is. They are
  audited by the existing `agent_registry` path: an `agentic/skills`
  CONFIG_CHANGE row whose data hash is taken over the stored skill text.
  The audit row has no free-text field, so name, version and publisher go
  to the structured event log line for the same action, not into the chain. `run` goes through the existing skill path, so tiers, the deny
  list and the autonomy mode apply unchanged.
- **Staging path**: the host uploads to
  `/var/nxworkflows/incoming/<name>.json` (inside the ACL `rw` set; the
  short suffix keeps a 24-character name inside EFS2's 32-byte path
  component); the install verb reads it and deletes it on success.

## 9. Host side

`tools/nxdev.py` gains a `workflow` group:

| Command | Does |
|---|---|
| `nxdev workflow new <name> [--yaml]` | Writes a commented starter file. |
| `nxdev workflow check <file> [--device]` | Validates against the same rules as the kernel. Offline it checks step tools against the repo seed; with `--device` against the tool list the device reports. Prints the canonical JSON with `--emit`. |
| `nxdev workflow push <file>` | Check, convert, upload, run `agent workflow install`, print the device's answer. |
| `nxdev workflow run <name> [k=v …]` | Runs it and streams the console output. |
| `nxdev workflow list` / `remove <name>` | Thin wrappers over the device verbs. |

The validation logic lives in one importable module (`tools/nxworkflow.py`)
so `nxdev` and tests share it. YAML is read with PyYAML `safe_load` when it
is installed; without it `nxdev` accepts JSON only and says so.

## 10. Tests and docs

- Shared fixtures `tests/fixtures/workflow/` (accepted files with their
  expected `SKILL.md` rendering, refused files with their error code), read
  by a Rust host test and a Python test.
- Host tests for `parse_workflow` in the crate that already covers
  `agent_manifest`.
- `make test-workflow-deploy`: QEMU, two boots — install, list, info, run
  with an input, planner route picks it, refusals (unknown tool, name
  collision, bad format, agent origin), reinstall as upgrade, boot 2 still
  has it, remove.
- `examples/nxworkflows/ward-morning-check/` in both YAML and JSON.
- Guide `docs/development/workflows.md`; updates to
  `docs/architecture/agent-skills-and-routing.md`, `README.md`,
  `HANDBOOK.md` and `AGENTS.md`.

## 11. Left to the builder

- Exact error-code names and the `info` / `list` line layout.
- Where the pure parser's tests sit and how the QEMU scenario is split.
- Whether `to_skill_markdown` renders `inputs` and lists inline or block
  style, as long as `parse_skill` round-trips it.
- How `nxdev workflow check --device` obtains the tool list.

## 12. Limits to state in the docs

QEMU and host tested only until a board run; `publisher` is a label, not an
identity, until signing exists; a workflow is exactly as capable as the tools
the device already has.

## 13. Corrections after the code check (2026-12-06)

Made after owner approval; each is the author's call, not an owner decision.

1. Staged file is `<name>.json`, not `<name>.workflow.json` (EFS2 32-byte
   component limit). The developer's own file keeps the long suffix.
2. Audit: the chain row keeps its existing shape; version and publisher go
   to the event log.
3. `agent workflow run` keeps today's resolution order; installed workflows
   are appended, not put in front.
4. `info` dropped in favour of extending the existing `show`.
5. Inputs are all required; `required: false` removed.
6. `agent skill` verbs refuse installed workflows and a hand-written
   `origin`.
7. Running an installed workflow needs the same autonomy tier as `agent
   skill run`. **Open for the owner**: if a workflow whose steps are all
   advisory should run under a lower tier, that is a separate, deliberate
   change to the skill executor's gate.
