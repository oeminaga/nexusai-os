# Agent package — design

Date: 2026-12-06. Status: stages 1 to 3 built the same day on branch
`feat/workflow-file`; host-tested and QEMU-tested, not board-tested. The owner
settled section 12 (see there). Where the build differs from this text,
section 13 says how; the guide `docs/development/packages.md` describes what
exists.

## 1. Intent

Developers and providers outside the kernel team ship everything an agentic
solution needs as one deployable package, written in JSON or YAML, and
install it on a NexusAI device without an OS rebuild: workflows, skills,
tools, prompts, policies, a configured agent, and the model it runs on.

Owner decisions (2026-12-06): a file format that is deployed and executed;
JSON or YAML for every part; the device reads JSON only and the host tool
converts; the package may carry system prompts, skills, tools, policy
libraries and agent configuration; models are chosen from the supported
list, never shipped.

Author's assumptions, not owner decisions (marked "assumed" below): what a
policy controls, that prompts are scoped, the signing rule, the stage order.

## 2. Goals

1. One manifest, `<name>.nxpackage.json` (or `.yaml` on the host), with
   six optional sections: `tools`, `skills`, `workflows`, `prompts`,
   `policies`, `agents`.
2. Install, upgrade and removal as one unit, audited as one change, restored
   at boot.
3. Host commands `nxdev package new|check|sign|push|list|remove`; device
   verbs `agent package install|list|show|remove` and `agent use <agent>`.
4. Host check and device parser agree through shared fixtures.
5. A single workflow file (stage 1) keeps working as the simple case.

## 3. Non-goals

- Packages writing device security settings (firewall, network policy, file
  ACL, zero-trust client policy). Those keep their own signed channels.
- Replacing the device-wide planner or synthesis prompts.
- Packages carrying Python, Wasm or native code (apps and drivers have their
  own packages).
- Schedules and event triggers; a public catalog; an on-device editor.
- Enabling a remote model, or raising the autonomy mode, from a package.

## 4. Anti-goals

- A package must never raise what the agent may do beyond what the device's
  operator has set. Policies and agent limits only tighten.
- No unsigned package may add a tool, a prompt, a policy or an agent
  (assumed).
- A package never ships model weights; it selects among supported models.
- No YAML parser in the kernel. No edits under `.agents/nexusai/`.
- The agent cannot install, remove or select a package or agent itself.

## 5. Approaches considered

1. **One manifest file with sections, large files beside it (chosen).** The
   manifest is small JSON; a model's weights travel as a separate file named
   and hashed in the manifest. One parser, one signature over the manifest,
   which in turn pins every other file by sha256.
2. **A folder of separate files per item** (as the in-repo seed is laid
   out). Familiar to the kernel team, but there is no single thing to sign,
   review or version, and partial uploads become a state to handle.
3. **A binary archive** (as driver packages are). One file even with a
   model, but multi-GiB archives must be unpacked on a device with little
   spare storage and RAM, and authors lose the readable file they asked for.

## 6. The manifest

```yaml
format: nxpackage/1
name: acme-ward-kit
version: 1.0.0
publisher: acme-medical
description: Ward round checks for ACME monitors

tools:      # same keys as a tool manifest (agent-skills-and-routing.md 3.1)
  - name: acme_bed_status
    description: Show one bed's monitor status
    cli_template: "monitor status bed={arg}"
    parameters: { bed: { type: string, required: true } }
    tier: advisory

skills:     # same keys as a workflow file, minus format/version/publisher
  - name: acme-bed-review
    description: Review one bed and journal the result
    inputs: { bed: { type: string } }
    steps:
      - { id: bed, cmd: "acme_bed_status ${bed}" }
      - { id: note, cmd: agent_journal, needs: [bed] }

workflows:  # as skills; `inject: never` by default (run by name)
  - name: ward-morning-check
    description: Morning device check before clinic hours
    steps:
      - { id: os, cmd: status }
      - { id: storage, cmd: storage_status, needs: [os] }

prompts:
  - name: acme-ward-style
    text: "Report storage before network. Never include patient names."

policies:
  - name: acme-ward-rules
    allow_tools: [status, storage_status, acme_bed_status, agent_journal]
    max_tier: advisory
    egress: deny
    require_approval: []

agents:
  - name: acme-ward-agent
    description: Ward round assistant for ACME monitors
    prompt: acme-ward-style
    policy: acme-ward-rules
    tools: [status, storage_status, acme_bed_status, agent_journal]
    skills: [acme-bed-review]
    workflows: [ward-morning-check]
    model: primary             # a supported model id from the device's list
    max_steps: 6
    temperature: 0
```

Rules common to all sections: unknown keys refused; names use the existing
24-character alphabet and share the registry namespace; every cross-reference
(`prompt`, `policy`, `model`, tool and skill names) must resolve inside the
package or to something already on the device; the manifest is at most
256 KiB.

## 7. Behaviour of each section

- **Tools, skills, workflows** install into the existing registry, tagged
  with the owning package. A tool's command still passes the run-time
  authorization an operator's typed command passes.
- **Prompts** (assumed) are extra instruction text used only while an item
  of the same package is running or an agent that names the prompt is
  active. Bounded in size (builder to measure; start at 1 KiB).
- **Policies** (assumed) are checked before each step of the package's
  items, or of every step while an agent naming the policy is active:
  `allow_tools` (anything else is refused), `max_tier`, `egress: deny`
  (refuses tools marked `egress`), `require_approval` (named tools need a
  typed yes from a person). The device's own gates apply afterwards,
  unchanged.
- **Agents**: `agent use <name>` (operator-only, audited, RAM-only until a
  later decision on persistence) makes one active; `agent use default`
  returns to the built-in agent. The active agent's catalog is limited to
  its listed tools, skills and workflows.
- **Models** (owner decision 2026-12-06: supported models only): a package
  never ships weights. An agent's `model` names one entry of the device's
  supported-model list: the role names `primary`, `planner`, `coder`, or the
  id of a model pack the image carries (the device reports the list with
  `agent package models`; `nxdev package check --device` validates against
  it, and offline against a list file in the repo). Selecting an agent whose
  model is not present or not loaded is refused with the reason; the device
  never loads, unloads or downloads a model because a package asked.

## 8. Trust

- A package with only `skills` and `workflows` may be unsigned (stage 1
  behaviour); every listing says `unverified`.
- Any other section requires a valid signature over the canonical manifest,
  using the NSMF publisher scheme drivers and apps use (hybrid, ML-DSA-65
  component required by default). Install prints the full list of what will
  be added and needs a typed yes from a signed-in Admin.
- Install is all-or-nothing: every item is validated before anything is
  written; a failed step leaves the device as it was.

## 9. Known constraints to state plainly

- An agent with its own prompt pays a slower first request after boot.
- Which model an agent may name depends on the image; a package that names
  a model the device lacks installs, but its agent cannot be selected.

## 10. Developer tooling (owner request 2026-12-06)

The path drivers have today, extended to workflows and packages:

- **Shared CLI** `tools/vscode-nexusai/src/cli.js` gains `new-workflow`,
  `check-workflow`, `push-workflow`, and from stage 2 `new-package`,
  `check-package`, `sign-package`, `push-package`. They call
  `tools/nxworkflow.py` / `tools/nxdev.py`; no rule is re-implemented in
  JavaScript.
- **VS Code extension** `tools/vscode-nexusai`: the matching palette
  commands, a JSON Schema for `*.workflow.json|yaml` and
  `*.nxpackage.json|yaml` (completion and inline errors; generated from the
  one rule set and drift-checked), and check-on-save diagnostics showing the
  `WFnn` code.
- **Assistant skills**: a focused host-side skill
  `.agents/skills/nexusai-workflow/` teaches an assistant to write, check
  and (only on the user's confirmation) deploy a workflow;
  `.agents/skills/nexusai-os-dev/` gains a pointer to it. It reaches Claude
  Code, Codex and the other assistants through the extension's existing
  assistant-integration mechanism, never hand-copied files.
- **Scaffolded project instructions**: `nxdev workflow new --assistant`
  also writes `AGENTS.md` / `CLAUDE.md` into the developer's project, as the
  sensor kit's `nxss_new.py` does.
- These are host-side files under `.agents/skills/`, not device data, so
  the KV seed is not affected.

## 11. Stages

1. Workflow file, unsigned (approved spec and plan of 2026-12-06), plus the
   workflow part of the developer tooling.
2. Package manifest with tools, skills, workflows, prompts, policies;
   signing; policy check; scoped prompts; package tooling.
3. Configured agents, `agent use`, supported-model selection.

Each stage ships with host tests, a QEMU gate and a guide section.

## 12. Settled by the owner (2026-12-06)

- A policy only tightens: allowed tools, highest tier, egress deny, approval
  list.
- A selected agent is forgotten at reboot.
- Packages are signed with a key the operator has provisioned on the device.
- Running a workflow still needs the Full autonomy mode.

## 13. Where the build differs

- The signing key is the device's existing config-signing key
  (`KeyRole::ConfigVerify`); no separate publisher key role was added.
- The manifest cap is 64 KiB (the signed-config limit), not 256 KiB.
- `model` names a role (`primary`, `planner`, `coder`) and is a requirement
  check; nothing routes inference by agent. `temperature` must be 0.
- Prompts and policies are resolved inside their own package only.
- Package tools use a subset of the tool manifest keys.
- The "typed yes" for `require_approval` is the verb `agent approve <tool>`.
- An agent's prompt is added to planning turns only, not to plain chat.
- Added after a security review: a signed package is replaced only by a
  signed one and removed only with an Admin sign-in; the installed-package
  directory is kernel-write-only; `nxdev` never sends the Admin sign-in.
- Added after the whole-branch review: any console line with `--by` stays
  out of the history; a package skill is spliced into a plan only if the
  package policy allows every step and none needs approval; approvals are
  withdrawn on agent or package changes and are not spent by a look-ahead;
  an item a package names cannot be removed under it.
