# Workflow files

A workflow file is one JSON or YAML file that describes a multi-step task
for the on-device agent. You write it on your own machine, check it there,
push it to a NexusAI device over SSH, and run it by name. No OS rebuild and
no reflash are needed.

Status: the device commands are tested in QEMU (`make test-workflow-deploy`,
which stages the file on the disk and types the commands on the console).
`nxdev workflow push|run|remove` are tested on the host against a simulated
device only; the SSH upload followed by an install has not yet run against a
kernel. Nothing has run on a physical board.

To add tools, prompts, policies or a configured agent, or to ship several
workflows as one unit, use a package: [packages.md](packages.md).

## What a workflow can and cannot do

- Each step calls a **tool that is already on the device** (`status`,
  `storage_status`, `net_status`, ...). A workflow cannot bring its own
  tools, scripts or code, and it cannot do anything an operator could not
  do by typing the same commands.
- Running it needs the same agent autonomy mode as `agent skill run`
  (currently `full`). Installing and removing need `staged` and are
  operator actions: the agent itself is refused.
- `publisher` is a label you choose. Nothing verifies it yet, and the device
  prints `(unverified)` next to it everywhere. Signed packages are planned
  (`docs/superpowers/specs/2026-12-06-agent-package-design.md`).
- No schedules, loops, conditions or nested workflows in this version.

## Quick start

```bash
# 1. Start from a template (add --yaml for YAML)
python3 tools/nxdev.py workflow new my-check --yaml

# 2. Edit my-check.workflow.yaml, then check it with the device's rules
python3 tools/nxdev.py workflow check my-check.workflow.yaml

# 3. Deploy and run (QEMU defaults shown; add --host/--port/--identity
#    /--known-hosts for a real device, as for every nxdev command)
python3 tools/nxdev.py workflow push my-check.workflow.yaml
python3 tools/nxdev.py workflow run my-check
```

A complete example in both forms is in
`examples/nxworkflows/ward-morning-check/`.

## The file

```yaml
format: nxworkflow/1
name: ward-morning-check
version: 1.0.0
publisher: acme-medical
description: Morning device check before clinic hours
examples:
  - run the ward morning check
tags: [daily, ward]
tier: advisory
guidance: Read-only sweep; report storage before network.
steps:
  - id: os
    cmd: status
  - id: storage
    cmd: storage_status
    needs: [os]
  - id: note
    cmd: agent_journal
    needs: [storage]
```

The JSON form is the same tree written as JSON. The device stores and reads
JSON only; `nxdev` converts YAML for you (YAML needs `pip install pyyaml`).

| Key | Required | Rule |
|---|---|---|
| `format` | yes | Exactly `nxworkflow/1`. |
| `name` | yes | `a-z 0-9 _ -`, starts with a letter or digit, at most 24 characters. Must equal the file name (`<name>.workflow.yaml`). Must not be the name of an existing tool, skill or built-in workflow. |
| `version` | yes | `MAJOR.MINOR.PATCH` in digits. Shown in listings; pushing the same name again replaces the installed one whatever the version. |
| `publisher` | yes | Same characters as `name`. A label only. |
| `description` | yes | One line, at most 256 bytes. The agent's planner reads it to decide when the workflow fits a request. |
| `steps` | yes | 1 to 64 steps, run in dependency order. |
| `steps[].id` | yes | Letters, digits, `_`, `-`; at most 32 characters; unique. |
| `steps[].cmd` | yes | A tool name, optionally followed by that tool's one argument. Plain printable ASCII without `"` or `\`, at most 256 characters. Not `skill ...` or `dag ...`. |
| `steps[].needs` | no | Ids of **earlier** steps that must succeed first (at most 16). |
| `examples` | no | Up to 16 one-line sample requests (at most 160 bytes each). The strongest signal for routing a request to this workflow. |
| `tags` | no | Up to 16 extra routing words (`a-z 0-9 _ -`). |
| `tier` | no | `advisory`, `staged` or `full`; default `staged`. Information for the planner. What a step may actually do is decided when it runs. |
| `inject` | no | `on-match` (default: offered to the planner when a request matches) or `never` (run by name only). |
| `guidance` | no | Up to 4 KiB of text shown to the planner with the workflow. No code fences. |
| `inputs` | no | Up to 8 inputs, each `{ type: string }`. |

Unknown keys are refused. The file is at most 64 KiB.

### Inputs

```yaml
inputs:
  topic: { type: string }
steps:
  - id: hb
    cmd: handbook_search ${topic}
```

Every input is required, must be used by at least one step as `${name}`,
and every `${name}` must be a declared input. Pass values when running:

```bash
python3 tools/nxdev.py workflow run topic-look topic=firewall
```

Values are printable ASCII, at most 128 bytes, without
`" \ { } ; | & $ < >` or a backtick.

### Which tools exist?

`nxdev workflow check <file>` checks step tools against the tool list in
this repository. `nxdev workflow check <file> --device` asks the connected
device instead, which is what counts when you push. On the device,
`agent tool list` prints them.

## Host commands

| Command | Does |
|---|---|
| `nxdev workflow new <name> [--yaml] [--out DIR]` | Writes a starter file. Never overwrites. |
| `nxdev workflow check <file> [--device] [--emit]` | Validates. `--emit` prints the JSON that would be pushed. |
| `nxdev workflow push <file>` | Checks, uploads to `/var/nxworkflows/incoming/<name>.json`, installs, prints the device's answer. |
| `nxdev workflow run <name> [k=v ...]` | Runs an installed workflow and prints its output. |
| `nxdev workflow list` | Lists workflows on the device. |
| `nxdev workflow remove <name>` | Removes an installed workflow. |

A refused file exits with status 2 and one line, for example
`nxdev: WF09 steps: duplicate step id`.

## Editor and AI assistant support

- **VS Code** (`tools/vscode-nexusai`): commands *New Workflow File*, *Check
  Workflow File*, *Check and Deploy Workflow File* and *Run Installed
  Workflow*; completion and inline errors from a generated JSON Schema; the
  check also runs on save and shows the refusal code.
- **Shared CLI**: `node tools/vscode-nexusai/src/cli.js new-workflow |
  check-workflow | push-workflow | run-workflow` (they call `nxdev`).
- **AI assistants** (Claude Code, Codex, Kimi Code): the repository skill
  `nexusai-workflow` (`.agents/skills/nexusai-workflow/SKILL.md`).
  `nxdev workflow new <name> --assistant` also writes `AGENTS.md` and
  `CLAUDE.md` next to a new file, for a project outside this repository.

## Device commands

```text
agent workflow install /var/nxworkflows/incoming/my-check.json
agent workflow list
agent workflow show my-check
agent workflow run my-check [k=v ...]
agent workflow remove my-check
```

An installed workflow is stored as a skill, so it survives a reboot, the
planner can choose it for a matching request, and every install and removal
is an audited configuration change. `agent skill` commands refuse to
overwrite or remove it, and a tool it uses cannot be removed while it is
installed.

Notes:

- `nxdev workflow run` exits 0 only when the device reports every step done
  (`dag: done ok=N failed=0 skipped=0`). A refused or partial run exits 1.
- Each install, upgrade and removal is written to the device's event log
  with name, version and publisher, and to the audit chain.
- If a later OS image adds a tool or skill with the name of an installed
  workflow, that workflow is not loaded. `agent workflow list` shows it as
  `NOT LOADED (name taken)`; remove it and install it under another name.
- In YAML, write multi-line `guidance` with `|-` (not `|`): text may not end
  with a line break.

## Refusal codes

| Code | Meaning |
|---|---|
| `WF01` | Not valid JSON/YAML (or not UTF-8, or cut short). |
| `WF02` | Larger than 64 KiB. |
| `WF03` | `format` is not `nxworkflow/1`. |
| `WF04` | A required key is missing or has the wrong type. |
| `WF05` | Unknown or repeated key. |
| `WF06` | Bad `name`, or (host only) it differs from the file name. |
| `WF07` | Bad `version`. |
| `WF08` | Bad `publisher`. |
| `WF09` | Bad steps: none, duplicate id, `needs` not naming an earlier step, bad `cmd`, or (host check) an unknown tool. |
| `WF10` | Bad inputs: more than 8, wrong shape, unused, or `${...}` not declared. |
| `WF11` | Text the device cannot store unchanged: a multi-line or quoted `description`/example, a tag with other characters, a code fence in `guidance`, a control or bidirectional-text character (C0/C1 controls, U+200B..U+200F, U+2028..U+202E, U+2060..U+2069, U+061C, U+FEFF). |
| `WF12` | `tier` or `inject` value not allowed (`inject: always` is refused). |

The device can also answer `unknown tool`, `name taken`, `not a workflow`,
or `... is operator-only`.

## For maintainers

- Kernel parser: `src/kernel/workflow_file.rs` (pure). Registry rules:
  `agent_registry::install_workflow` / `remove_workflow`. Console verbs in
  `src/kernel/cli.rs`.
- Host mirror: `tools/nxworkflow.py`. Both sides read
  `tests/fixtures/workflow/` (regenerate with `make_fixtures.py` there);
  change a rule in both and in this guide.
- Tests: `cargo test --target host-tuple --tests workflow`, `make
  test-nxdev`, `make test-workflow-deploy`.
- Design: `docs/superpowers/specs/2026-12-06-workflow-file-design.md`.
