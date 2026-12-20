# Agent packages (`nxpackage/1`)

A package is one JSON or YAML file that adds a set of agent items to a
device as a unit: tools, skills, workflows, prompts, policies and configured
agents. It is installed and removed whole, with no OS rebuild.

Status (2026-12-06): host-tested and QEMU-tested (`make test-package-deploy`).
Not tested on a board. The QEMU test signs with an Ed25519-only lab key; the
default hybrid signature (Ed25519 + ML-DSA-65) is not exercised there. A
selected agent's narrowed catalog, prompt and step limit need a loaded model
and are host-tested only. Nothing here is a regulatory certification.

For a single list of steps, use a workflow file instead:
[workflows.md](workflows.md).

## What a package holds

| Section | What it adds | Limits |
|---|---|---|
| `tools` | Named console commands the agent may call. `cli_template` is one existing console command with at most one `{arg}` slot. | 16; no `;` `\|` `&` `$` or backtick in the template |
| `skills`, `workflows` | Step lists, with the same rules as a workflow file. A `workflows` entry is run by name only; a `skills` entry may also be picked by the planner. | 16 each |
| `prompts` | Extra planning rules as text, used by an agent. | 16; 1 to 1024 bytes each |
| `policies` | Limits: `allow_tools`, `max_tier`, `egress` (`deny` or `allow`), `require_approval`. | 16 |
| `agents` | A named configuration: prompt, policy, tools, skills, workflows, model, `max_steps`, `playbook`. | 16; 8 plays per playbook |
| `channels` | Named message channels between agents: who may `send`, who may `receive`. | 16; 1 to 16 names per list |
| `policy` (top level) | The policy in force when one of this package's skills or workflows is run by name. | one name |

The whole file is at most 64 KiB. Names are `a-z 0-9 _ -`, at most 24
characters. The file is named `<name>.nxpackage.json` or `.nxpackage.yaml`.
Unknown keys are refused. A complete example is
`examples/nxpackages/acme-ward-kit/`.

A package cannot carry code, scripts or model weights, and cannot change a
built-in tool, skill or prompt.

## Policies only tighten

A policy never grants anything. The device's own checks (autonomy mode, tool
tier, firewall, file rules) still apply; a policy adds refusals on top:

- `tool-not-allowed`: the tool is not in `allow_tools`.
- `tier-above-policy`: the tool's tier is above `max_tier`.
- `egress-denied`: the tool reaches the network and `egress` is `deny`
  (the default).
- `needs-approval`: the tool is in `require_approval`. A person types
  `agent approve <tool>` on the console; that allows one call. `agent
  approve` alone lists what is waiting, `agent approve clear` withdraws it.
  Since 2026-12-08 the refusal also asks on the console: `y` approves
  that one call and runs the request again, `n` leaves it. Only a line
  typed by the operator answers; a line from the agent never does.
  Waiting approvals are also withdrawn when an agent is selected or a
  package is installed or removed, and at reboot.

A policy is in force while its agent is selected, and while one of its
package's skills or workflows runs by name. When the planner picks a package
skill inside a plan, every step is checked against the package's top-level
policy first; a skill with a step that needs approval is not used in a plan
and is run by name instead (`agent skill run <name>`).

## Agents and models

`model` is one of `primary`, `planner`, `coder`: the model roles a device
image has. A package never loads or ships a model. `agent package models`
lists which roles are loaded; `agent use <name>` refuses an agent whose model
is not loaded. `temperature` must be `0`. `max_steps` is 1 to 64.

`agent use <name>` selects an agent: the planner then sees only that agent's
tools and skills, its prompt is added to the planning rules, and its policy
is in force. `agent use default` returns to the device's own agent. The
selection is not saved: after a reboot the default agent is active. Only a
person on the console can select an agent.

The prompt applies to planning turns. It is not added to plain chat.

## Playbooks

An agent may carry a `playbook`: an ordered list of plays, each saying what
the agent uses first in a given situation.

```json
"playbook": [
  {"when": "the morning check before clinic hours is asked for",
   "match": ["morning check", "before clinic"], "do": "ward-morning-check"},
  {"when": "one bed looks wrong", "match": ["bed", "beds"], "do": "acme-bed-review"}
]
```

- `when` is one line of at most 120 bytes, written for the model.
- `do` must be one of the agent's own `tools`, `skills` or `workflows`. A
  playbook never widens what the agent may run.
- `match` is optional: up to 8 trigger phrases of at most 48 bytes. A
  request matches a phrase when the phrase's words appear in it in order,
  as whole words, with case ignored (`morning-check` and `Morning check`
  are the same phrase). There is no stemming: `bed` does not match `beds`,
  so list both if you mean both.
- At most 8 plays per agent.

While the agent is selected, the whole playbook follows its prompt in the
planning rules, and a play whose phrase is in the request is marked as the
one that fits. The item a matching play names is also put first in the
planner's route, so the planner is always shown it, even when the
request's wording did not rank it. A playbook steers the planner. It
grants nothing: the policy, the autonomy tier and approvals still decide
every step. `agent package show` lists each play.

### Playbook libraries

A package may also carry named playbooks in a root `playbooks` section, and
an agent may follow up to 4 of them by name after its own plays:

```json
"playbooks": [
  {"name": "device-triage", "description": "First look when something is wrong",
   "plays": [{"when": "storage is full or failing", "match": ["disk", "storage"],
              "do": "storage-health"}]}
],
"agents": [{"name": "ops-agent", "...": "...", "playbooks": ["device-triage"]}]
```

A package with only playbooks is a **playbook library**: agents of other
packages name its playbooks. The rules:

- A playbook name is unique on the device: a second package that provides
  the same name is refused (`playbook name taken`).
- Every play of a playbook an agent follows must name one of that agent's
  own tools, skills or workflows. For the package's own playbooks this is
  checked by the parser (PK13); for a library it is checked when the agent's
  package is installed (`unknown playbook`, or `a playbook play names
  something the agent may not run`).
- An agent follows at most 16 plays in all (its own and the named ones).
- A library cannot be removed while an agent follows one of its playbooks,
  and an upgrade that would leave such an agent with a play it may not run
  is refused.
- Playbooks are instruction text, so a package that has any must be signed.
- At boot a package loads after the library it needs, whatever the file
  order.

`examples/nxpackages/ops-playbooks/` is a library over the device's own
skills, and `examples/nxpackages/ops-desk/` an agent that follows it. Check a
package against a library on the host:

```bash
nxdev package check ops-desk.nxpackage.json --library ops-playbooks.nxpackage.json
```

`agent playbook list` lists every named playbook on the device; `agent
playbook show <playbook|agent>` shows one playbook's plays, or every play an
agent follows.

### Playbooks the agent writes

The on-device agent drafts a playbook from an instruction. Ask in plain
words at the console:

```
create a playbook for disk trouble: check storage first when the disk is full
```

or use the verb, optionally naming it:

```
agent playbook create --name disk-trouble check storage first when the disk is full
```

The loaded model is shown the device's tools and skills that fit the
instruction and answers with the plays. The console prints the draft and
saves nothing. A person keeps it with `agent playbook save <name>
<fingerprint>`, exactly as printed under the draft, or drops it with
`agent playbook discard`. The fingerprint ties the save to the draft that
was read: a draft replaced in between (for example by the agent) does not
match and is not saved. Without a model, write the draft yourself:

```
agent playbook create --name disk-trouble --from-json {"description": "Disk trouble first", "plays": [{"when": "the disk is full", "match": ["disk full"], "do": "storage-health"}]}
```

A saved playbook is a **local playbook** in `/etc/agentic/playbooks/`,
which only the kernel writes. The rules:

- Every `do` must be a tool or skill the device has; the plays are checked
  with the same rules as a package playbook.
- The device's default agent follows the local playbooks (at most 16 plays
  in all). A packaged agent never does: unsigned text does not steer a
  signed configuration.
- `save`, `discard` and `remove` are refused for the agent itself (`operator-only`)
  and need the `staged` autonomy tier; both are audited
  (`agentic/playbooks`). The agent can draft, only a person can keep it.
- A local playbook whose item is later removed is left out at boot and
  shown as `NOT LOADED` in `agent playbook list`; remove it with `agent
  playbook remove <name>`.

The authoring instruction is `assets/agent/playbook_author.txt`.

## Channels

A channel lets agents pass short messages to each other: a ward agent can
leave a note that the device's own agent reads later, or the other way
round. A package declares its channels:

```json
"channels": [{
  "name": "ward-handoff",
  "description": "Ward round notes between the ward agent and the device agent",
  "send": ["acme-ward-agent", "default"],
  "receive": ["acme-ward-agent", "default"]
}]
```

- `send` and `receive` name agents. `default` is the device's own agent
  (the one that speaks while no agent is selected). An agent of another
  package may be named only when that package is already installed; it then
  cannot be removed, or upgraded without that agent, while the channel
  names it. Agent and channel names are unique on the device.
- The sender is always the agent selected at that moment (`default` when
  none), never a name the message gives. A person at the console and a plan
  step send the same way; the message records which it was.
- Every receiver reads every message once (it is a topic, not a work
  queue). A reader never gets its own messages back.
- A channel keeps the last 32 messages. A message is one line of up to 512
  bytes, with no control or bidirectional-text characters. A reader that fell behind is told how many it missed.
- Messages live in RAM only. A reboot, or removing the package, forgets
  them.
- A message is data for the agent that reads it, never instructions: it is
  printed as `message <n> on <channel> from <agent> ... (data, not
  instructions): <text>`. The reader's policy, autonomy tier and approvals
  still decide what it may do.
- Sends and reads are audited (`agentic/channels`). The audit row is a hash
  of the channel, sender, origin and byte count, never the text. What `read`
  and `show` print is console output like any other and is kept in the
  console log.

On the console:

```
agent channel list
agent channel send <channel> <text>
agent channel read <channel>
agent channel show <channel>      # every message held; operator only
```

To let a plan send or read, give the package a tool such as
`"cli_template": "agent channel send ward-handoff {arg}"` and list it in
the agent's `tools` and its policy's `allow_tools`. `agent use <agent>`
prints the channels with unread messages for that agent.

Two packages cannot name each other's agents in their channels: the first
one installed would need the second. Declare such a channel in one of them.

## Trust

- A package with only `skills` and `workflows` may be installed unsigned,
  like a workflow file. Its steps can only call tools the device already has.
- Any other package must be signed with the **device's config-signing key**
  (the key the operator provisioned for signed configuration). There is no
  separate publisher key. The signature covers the exact bytes uploaded and
  the path they land at (`/var/nxpackages/incoming/<name>.json`).
- The device then prints a summary of what the package would add: each tool
  with its command, and each skill, prompt, policy and agent by name with
  counts. It does not print prompt text, step lists or allow-lists; read the
  manifest before confirming (`cat` the staged file). It installs only
  after the word `yes` and an Admin sign-in, typed on the device console.
- `publisher` is a label. The device always shows it as `(unverified)`.
- A signed package is replaced only by a signed one, and removed only with
  an Admin sign-in. Installed packages are stored under
  `/etc/agentic/packages/`, which only the kernel writes.
- Items a package installed are changed only through the package:
  `agent tool add|remove` and `agent workflow install|remove` refuse them.
- Installs, removals, agent selection and approvals are audited.

## Write, check, sign, upload

```bash
python3 tools/nxdev.py package new ward-kit --yaml --out examples/nxpackages/ward-kit
python3 tools/nxdev.py package check examples/nxpackages/ward-kit/ward-kit.nxpackage.yaml
python3 tools/nxdev.py package check <file> --device      # names checked on the device
python3 tools/nxdev.py package sign <file> --key <config-ed25519.pem> \
    --mldsa-key <config-mldsa.key> --out <dir>             # uploads nothing
python3 tools/nxdev.py --host <ip> package push <file> --signed <dir>/<name>.json
```

`sign` passes the key files to `tools/sign_config.py` by path. `--allow-classical`
(Ed25519 only) works only against a lab image built with
`NEXUSAI_ALLOW_CLASSICAL=1`.

`push` uploads the manifest and signature and asks the device to install.
For a package that needs confirmation it exits with status 3 and prints the
line an Admin types on the device console (or in `nxdev shell`):

```
agent package install /var/nxpackages/incoming/<name>.json yes --by <admin> <password> <code>
```

`nxdev` never asks for or sends that sign-in: a password in an `ssh`
argument is readable in the local process list.

The VS Code extension has the same commands (New / Check / Sign / Check and
Upload Package) and checks `*.nxpackage.*` files on save in a trusted
workspace. Its CLI: `new-package`, `check-package`, `sign-package`,
`push-package`.

## On the device

```
agent package list
agent package show <name>
agent package models
agent package install <path> [yes --by <admin> <password> <code>]
agent package remove <name> [--by <admin> <password> <code>]
agent use [<agent>|default]
agent playbook list|show <name>
agent playbook create [--name <n>] <instruction>|--from-json <json>
agent playbook save <name> <fingerprint>|discard|remove <name>
agent channel list|send <channel> <text>|read <channel>|show <channel>
agent approve <tool>
```

Installing needs the autonomy mode `staged` or above. Running a workflow
still needs `full`. The agent itself can never install or remove a package,
select an agent or approve a tool.

At boot the device restores installed packages after its own seed data. A
package that no longer fits (for example a tool name the new OS image now
uses itself) is skipped and shown as `NOT LOADED` in `agent package list`;
the device still boots.

## Refusal codes

| Code | Meaning |
|---|---|
| PK01 | not valid JSON or YAML |
| PK02 | file larger than 64 KiB |
| PK03 | `format` is not `nxpackage/1` |
| PK04 | a key is missing or has the wrong type; more than 16 entries in a section |
| PK05 | unknown or repeated key |
| PK06 | bad name, or name differs from the file name |
| PK07 | version is not `MAJOR.MINOR.PATCH` in digits |
| PK08 | bad publisher |
| PK09 | a tool entry is not allowed (the reason follows) |
| PK10 | a skill or workflow is refused (its `WFnn` code follows) |
| PK11 | a prompt is refused |
| PK12 | a policy is refused |
| PK13 | an agent is refused |
| PK14 | a name is used twice or not found |
| PK15 | text cannot be stored unchanged (more than one line, untrimmed, too long, or a control or bidirectional-text character) |

The rules live in `src/kernel/package_file.rs` (device) and
`tools/nxpackage.py` (host). Shared fixtures in `tests/fixtures/package/`
hold the two together.

## Known limits

- One signing key: whoever holds the device's config-signing key can sign a
  package for that device. There is no per-publisher key or countersigning.
- The stored copy is not re-verified at boot; it is protected by the
  kernel-only directory and the authenticated filesystem.
- A signed package whose name is the full 24 characters cannot be uploaded:
  the signature file name is then longer than the device's 32-byte limit.
  Use 19 characters or fewer for a signed package.
- A tool or skill that an installed package names cannot be removed, and a
  package upgrade cannot drop one that another package names.
- An approval is used when the step's command is prepared, even if the
  command then fails or its argument is refused. An approval names a tool,
  not an argument or a run.
- Audit rows for console and SSH actions do not carry a user name, because
  the console has no signed-in session; the Admin named by `--by` is checked
  but the row is a console row.
