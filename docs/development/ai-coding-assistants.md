# NexusAI development in Claude Code, Codex, Kimi Code, and Antigravity

The repository exposes the same OS and driver workflows to Visual Studio Code,
Claude Code, Codex, Kimi Code, and Google Antigravity. All of them use the existing Makefile,
`tools/nxdrv.py`, `tools/nxdev.py`, and the shared dependency-free CLI at
`tools/vscode-nexusai/src/cli.js`. The assistants do not need a separate MCP
server, device agent, API key, or assistant-specific Python package.

## Install everything with one command

From the NexusAI OS repository root, using only Python 3:

```bash
python3 tools/install_dev_tools.py
```

Native launchers call the same installer and accept the same options:

- **Windows CMD:** `tools\install_dev_tools.cmd`
- **Windows PowerShell:**
  `powershell -ExecutionPolicy Bypass -File .\tools\install_dev_tools.ps1`
- **macOS:** `./tools/install_dev_tools.command` (also double-clickable)
- **Linux:** `./tools/install_dev_tools.sh`

On Windows, if directory symlinks are unavailable, the installer automatically
falls back to standalone skill copies; `--copy` requests that behavior
explicitly. Native Windows editor/assistant installation does not remove the
Rust/Clang/QEMU/MicroPython prerequisites for building NexusAI itself.

**Make is not needed to run the installer.** Its internal preflight checks the
Rust toolchain, targets and components, Node.js 18+, Python `cryptography`,
QEMU, Clang/`rust-lld`, OpenSSH, the pinned MicroPython tree, and VS Code. A
missing required prerequisite stops installation **before changing anything**
and prints the corresponding fix. Missing Make is reported as an OS-build
requirement but does not block editor/assistant installation.

Check from inside the installer without installing, or run the stricter full
development check (which requires Make):

```bash
python3 tools/install_dev_tools.py --check
python3 tools/check_dev_requirements.py
```

When Make is available, `make install-dev-tools` and `make check-dev-tools`
are optional wrappers; the installer never delegates its preflight to Make.

Installation registers the shared skills for Claude Code, Codex, Kimi Code, and
Antigravity in your user skill directories and installs the packaged extension
in VS Code and in the Antigravity IDE when their command-line launchers are
available. It is safe to rerun after
an update. Linked skills immediately follow this checkout; use `--copy` for
standalone copies instead. Normal installation needs no npm build step because
it uses the existing VSIX (Node.js remains required by the shared CLI). If the
VSIX is absent, the installer requires npm and builds it automatically.
`--skip-requirements` is an explicit editor-only escape hatch and is not
recommended for OS/driver development.

Preview or remove only tools owned by this installer:

```bash
python3 tools/install_dev_tools.py --dry-run
python3 tools/install_dev_tools.py --uninstall
```

Existing unrelated skills are never overwritten. Use `--skip-vscode` to
install only assistant skills (no extension in either editor), or `--home <temporary-directory>` for an
isolated installation test. After installation, restart an assistant that was
already running if it does not auto-discover new skills.

## Invoke the project skill

Open the NexusAI OS repository root in the assistant and use:

- **Claude Code:** `/nexusai-os-dev <request>`
- **Codex:** `$nexusai-os-dev <request>` (or select it through `/skills`)
- **Kimi Code:** `/skill:nexusai-os-dev <request>`; the shorthand
  `/nexusai-os-dev` also works when no system command has that name
- **Antigravity app and CLI:** `/nexusai-os-dev <request>`
- **Antigravity IDE:** describe the task and the agent picks the skill; the
  Customizations menu of the agent panel lists the active ones

Codex, Kimi, and Antigravity discover `.agents/skills/nexusai-os-dev/SKILL.md` directly.
Claude Code's `.claude/skills/nexusai-os-dev/SKILL.md` delegates to that same
canonical file, so workflow and safety updates have one source. Codex metadata
is in the skill's `agents/openai.yaml`.

Focused skills are invoked the same way, for example `/nexusai-app make an app
that counts visitors` in Claude Code or `$nexusai-app ...` in Codex:

| Skill | Use it to |
| --- | --- |
| `nexusai-app` | create, change, check and deploy a MicroPython or Rust app |
| `nexusai-medical` | write an app that asks patient records or sends readings to an EHR |
| `nexusai-fleet` | set startup apps, `app.profile`, vendor images, management profiles and the Bluetooth policy |
| `nexusai-ai` | add chat, document answers, voice or vision to an app |
| `nexusai-models` | load, switch, stage and diagnose models |
| `nexusai-model-dev` | convert, quantize, check and sign a model |
| `nexusai-driver` | create, build, sign and deploy a C or Rust driver |
| `nexusai-vision-gui` | write a window or a whole-screen live picture with the detector's results |
| `nexusai-workflow` | write workflow files and agent packages |
| `nexusai-rattle` | write and prove a Rattle app |
| `nxss-sensor` | make a sensor plug and play |

GitHub Copilot is pointed to the same files by
`.github/copilot-instructions.md`.

The `nexusai-os-dev` skill can guide kernel feature development, host and QEMU tests, EL0 I2C
and native EL1 driver generation, signing, and NXDRV
installation. It preserves strict host-key checking, deployment confirmation,
driver-scope enforcement, and the native EL1 full-privilege warning.

## The extension in Antigravity

Google ships two desktop programs. Extensions run in the **Antigravity IDE**.
The **Antigravity** app and the `agy` CLI cannot load them; there, use the
skills. The IDE takes the same VSIX as VS Code. The installer above finds the
`antigravity-ide` launcher (set `NEXUSAI_ANTIGRAVITY_CMD` for another path), or
install the package by hand from `tools/vscode-nexusai`:

```bash
antigravity-ide --install-extension nexusai-os-dev-<version>.vsix
```

You can also choose **Install from VSIX...** in the `...` menu of the IDE's
Extensions view. Tested on macOS in Antigravity IDE 2.10 (2026-12-22): the package
installs, all its commands register, and **Test Driver Toolchain** runs. The
commands that reach a device, and Windows and Linux, were not tried there.

### Use NexusAI in the Antigravity IDE

1. Install the IDE (macOS: `brew install --cask antigravity-ide`), then run
   `python3 tools/install_dev_tools.py` from the repository root. Restart the IDE
   if it was open.
2. Open the **NexusAI OS repository root** as the folder, not a subfolder. The
   agent then reads `AGENTS.md` and the skills in `.agents/skills/`.
3. Select the **NexusAI OS** icon in the Activity Bar, or open the Command
   Palette and type `NexusAI OS`, to build, run, and create apps and drivers.
4. For a device, set `nexusai.device.host` and the other `nexusai.device.*`
   settings from the [extension readme](../../tools/vscode-nexusai/README.md#device-configuration).
5. In the agent panel, describe the task, for example "Make a NexusAI app that
   counts visitors". Naming the skill (`nexusai-app`) in the request helps the
   agent choose it.

### Use NexusAI in the Antigravity app or CLI

1. Run `python3 tools/install_dev_tools.py --skip-vscode` to install only the
   skills. Inside this repository they are found even without this step.
2. Open the repository root as the project, or start `agy` in it.
3. Type `/nexusai-app build an app that counts visitors`, or any other skill from
   the table above. In the CLI, `/skills reload` picks up edited skills.
4. Build, test and deploy with the [shared command-line
   interface](#shared-command-line-interface); the agent can run it for you.
   Read what a deploy command will send, and to which device, before you approve it.

## Shared command-line interface

The CLI is usable directly by people and automation as well as by the skills:

```bash
node tools/vscode-nexusai/src/cli.js doctor

node tools/vscode-nexusai/src/cli.js new-driver \
  --name my-probe --kind el0-i2c --bus virtual0 --address 0x48 \
  --script-id 40 --version 1

node tools/vscode-nexusai/src/cli.js build-driver --name my-probe
node tools/vscode-nexusai/src/cli.js sign-driver \
  --name my-probe --key /path/to/operator-ed25519.pem
```

Native EL1 generation uses `--kind native-el1 --bus gic` with `--resident`,
`--irq`, or both. `new-driver` never builds or deploys; `sign-driver` never
uploads. Device changes use `nxdev` only after explicit target confirmation.
Private keys are passed by path and are never read by the CLI itself.

Other local commands are `build-kernel` and `test-drivers`, plus the app,
workflow and package commands (`new-app`, `check-app`, `new-app-profile`,
`sign-app`, `push-app`, `new-workflow`,
`check-workflow`, `new-package`, `check-package`, `sign-package` and the
`push-` / `run-` ones, which reach a device through `nxdev`), and
`new-rattle-app`, `prove-rattle-app` and `build-rattle-app` for
[Rattle apps](rattle-apps.md), with their own skill `nexusai-rattle`. Run the CLI
with `--help` for the complete synopsis.

## Optional Kimi Code plugin commands

Kimi's project skill needs no installation. For namespaced slash commands,
install the repository's local plugin from within Kimi Code:

```text
/plugins install /absolute/path/to/OS/integrations/kimi-code/nexusai-os
/reload
```

Kimi installs plugins per user, not per project. Installation copies the
plugin into Kimi's managed plugin directory; reinstall it after changing the
plugin source. The plugin adds:

- `/nexusai-os:doctor` — check host prerequisites without changing them;
- `/nexusai-os:new-driver` — generate a driver without deploying;
- `/nexusai-os:new-app` — create or change an app and check it, without deploying;
- `/nexusai-os:medical` — write an app that works with patient data, without signing or deploying;
- `/nexusai-os:fleet` — write and check an `app.profile`, vendor file or management profile;
- `/nexusai-os:models` — manage, convert or use a model, without deploying;
- `/nexusai-os:build` — build the kernel or an existing driver;
- `/nexusai-os:test` — run the tests covering a request;
- `/nexusai-os:deploy` — sign and deploy an explicitly confirmed package;
- `/nexusai-os:rattle` — write, prove or build a Rattle app without deploying;
- `/nexusai-os:status` — read device SSH/network status through `nxdev`.

The plugin prompts still read the canonical project skill. Use it only in the
NexusAI OS repository root.

## Validate or update the integrations

From `tools/vscode-nexusai`, run:

```bash
npm ci
npm run verify
```

The suite checks the shared CLI, Claude/Codex/Kimi files, Kimi placeholder
safety, platform launchers and Windows path handling, driver generation, real
EL0/EL1 cross-compilation, and VSIX packaging. The macOS launcher and real
PowerShell argument forwarding are exercised when available. Native Windows
CMD and native Linux execution require a Windows or Linux host/container; the
current development Mac provides neither. No test deploys to a device.
Assistant invocation syntax follows the
[Claude Code skills](https://code.claude.com/docs/en/skills),
[Codex skills](https://developers.openai.com/codex/build-skills), and
[Kimi Code skills](https://www.kimi.com/code/docs/en/kimi-code-cli/customization/skills.html)
and [Kimi plugin](https://www.kimi.com/code/docs/en/kimi-code-cli/customization/plugins.html)
and [Antigravity skills](https://antigravity.google/docs/skills)
documentation.
