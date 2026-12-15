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
| `agents` | A named configuration: prompt, policy, tools, skills, workflows, model, `max_steps`. | 16 |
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
| PK15 | text cannot be stored unchanged |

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
