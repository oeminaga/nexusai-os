---
name: nexusai-workflow
description: Write, check and deploy a NexusAI OS workflow file (nxworkflow/1) or agent package (nxpackage/1), in JSON or YAML. Use for requests to create, fix, validate, sign, push or run an agent workflow, or to package tools, skills, prompts, policies or a configured agent for a NexusAI device.
---

# NexusAI workflow files

A workflow file is one JSON or YAML file listing steps for the on-device
agent. Each step calls a tool that already exists on the device. The file is
checked on the host, pushed over SSH and run by name; no OS rebuild is needed.

Read `docs/development/workflows.md` before writing a file. It is the
reference for every key, limit and refusal code. Do not write keys from
memory: unknown keys are refused.

## Rules

- Use the repository's commands. The file rules live in
  `tools/nxworkflow.py`; never re-implement or guess them.
- Never invent tool names. A step's `cmd` starts with a tool the device
  already has. List them from the repository seed (`.agents/nexusai/tools/`)
  or from the device (`check-workflow --device`). Use the canonical tool
  name, not an alias.
- A workflow cannot carry tools, scripts, prompts or code, and has no loops,
  conditions or schedules. If the request needs one of these, say so instead
  of working around it.
- The file name must be `<name>.workflow.json` or `<name>.workflow.yaml`,
  with `<name>` equal to the `name` key.
- `publisher` is a label. Nothing verifies it, and the device shows it as
  unverified. Never describe a workflow as signed, verified or certified.
- Do not edit files under `.agents/nexusai/`; that is device seed data.
- A step runs with the device's own limits, and they are not the file's to
  change. Reading a document (`doc_info`, `doc_text`, `doc_find`, `doc_tables`)
  and looking at radios (`bt_status`, `bt_scan`, `wifi_status`, `wifi_scan`) run
  at the lowest level. Connecting, reading or writing a Bluetooth device,
  pairing (`bt_connect`, `bt_read`, `bt_write`, `bt_pair`, ...) and joining Wi-Fi
  (`wifi_connect`) need autonomy `full`. The agent uses only Bluetooth links it
  opened itself and can never switch the radio or forget a pairing.
- Never write a Wi-Fi password, a sign-in or a key into a workflow, a package,
  a prompt or a playbook: the file is stored readable on the device. The
  person types `wifi connect <name> <password>` at the console instead. With a
  remote model in use the device refuses the agent's password join and pairing.
- No step may read patient records or send results. Those go through a signed,
  approved app (`.agents/skills/nexusai-medical/SKILL.md`).

## Write and check

```bash
node tools/vscode-nexusai/src/cli.js new-workflow --name my-check --yaml
node tools/vscode-nexusai/src/cli.js check-workflow \
  --file examples/nxworkflows/my-check/my-check.workflow.yaml
```

`new-workflow` writes a small valid file (add `--out <directory>` to choose
the place, `--assistant` to also write `AGENTS.md` and `CLAUDE.md` there).
Run `check-workflow` after every edit. A refusal prints a code `WFnn` and
the reason; the table in `docs/development/workflows.md` explains each code.
Fix the file and check again until it passes. Both commands touch no device.

## Deploy and run only with confirmation

Installing changes a device. Before `push-workflow`, confirm the target host
and the exact file with the user. An explicit deployment command from the
user is that confirmation; otherwise ask. Never add `--insecure` except for
an explicit isolated-lab request, and never read or print private-key
contents.

```bash
node tools/vscode-nexusai/src/cli.js push-workflow \
  --file examples/nxworkflows/my-check/my-check.workflow.yaml \
  --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts
node tools/vscode-nexusai/src/cli.js run-workflow --name my-check \
  --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts
```

Inputs follow the name as `key=value`. The device decides: installing needs
the agent autonomy mode `staged`, running needs `full`, and the device's
answer is final. Do not try to change the autonomy mode, the file ACL or
audit settings to make a push or run succeed; report the refusal to the user.

`python3 tools/nxdev.py workflow list` and `workflow remove <name>` list and
remove installed workflows. Removing is also a device change: confirm first.

## Packages: tools, prompts, policies, agents

When the request needs more than a list of steps (a new tool, a prompt, a
policy, a configured agent, or several workflows as one unit), write a
package. Read `docs/development/packages.md` first; it is the reference for
every key, limit and `PKnn` refusal code.

```bash
node tools/vscode-nexusai/src/cli.js new-package --name ward-kit --yaml
node tools/vscode-nexusai/src/cli.js check-package \
  --file examples/nxpackages/ward-kit/ward-kit.nxpackage.yaml
```

- A tool's `cli_template` is one console command that already exists. Never
  invent a command, and never try to chain commands.
- `model` is `primary`, `planner` or `coder` only. A package cannot ship or
  load a model. `temperature` is `0`.
- A policy only adds limits. Do not describe it as granting access.
- An agent may carry a `playbook`: up to 8 plays `{when, match?, do}`, where
  `do` is one of that agent's own tools, skills or workflows. A root
  `playbooks` section makes named playbooks other agents follow (a playbook
  library); check a package that uses one with
  `python3 tools/nxdev.py package check <file> --library <library file>`.
  A playbook steers the planner and never widens what the agent may run.
- A root `channels` section lets agents pass short one-line messages; each
  channel lists who may `send` and who may `receive`. Messages are kept in
  memory only and reach the reader marked as data, not instructions.
- Playbooks, channels, prompts, tools, policies and agents are all signed
  content. Only a package of skills and workflows may be unsigned.
- A package that adds tools, prompts, policies or agents must be signed with
  the device's config-signing key. Signing (`sign-package`) is the user's
  act: run it only on an explicit request, pass key files by path, and never
  read, print or copy a key. Never add `--allow-classical` except for an
  explicit lab-image request.
- `push-package` uploads. The device installs a signed package only after an
  Admin types the confirmation on the device console. Never ask for, store
  or send that sign-in, and do not try to work around it.
- The publisher stays unverified. Never call a package verified or certified.

## Finish with evidence

Report which file was written, the result of the last `check-workflow`, and
whether anything was deployed. If the tooling itself was changed, run
`make test-nxdev`, the package tests (`pytest tests/python/test_nxpackage.py
tests/python/test_nxdev_package.py`), and `npm ci && npm run verify` in `tools/vscode-nexusai`.
State what was not verified. Never claim production readiness, regulatory
certification or physical-board verification from a host or QEMU result.
