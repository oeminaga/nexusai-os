# NexusAI OS Development Tools for VS Code

This extension exposes the repository's existing build, test, packaging, signing, and deployment workflows inside Visual Studio Code. It does not replace the Makefile, `tools/nxdrv.py`, or `tools/nxdev.py`; every operation uses those tools so terminal and editor workflows have the same behavior.

## Features

- Build the bare-metal kernel and launch it in QEMU, with an Apple HVF option.
- Run host tests and the QEMU CLI integration suite.
- Generate a new EL0 I2C probe or native EL1 resident/IRQ driver under `examples/nxdrivers/`.
- Build an `NXDRV001` package, sign its NSMF manifest with the operator key, verify the upload, and install it through `nxdev`.
- Discover and build the existing `virtual_probe` and `native_irq` examples as well as generated projects.
- Assemble a MicroPython app project from a GUI template, libraries and agent
  skills, with a brief for the AI coding agent that writes the code.
- Deploy and run a MicroPython file or tool directory in its device sandbox.
- Sign a Python app with the rights you list, and deploy it; add an `app.profile`.
- Start, prove, build and deploy a [Rattle app](#rattle-apps-experimental) (experimental).
- Show device status, list installed drivers, run one console command, or open an interactive SSH console.
- Provide `nexusai` tasks for use from `tasks.json`, keybindings, or compound tasks.

The extension is a workflow frontend, not a GDB stub, kernel debugger, regulatory certification tool, or way to bypass signatures, driver scopes, bus ownership, filesystem ACLs, RBAC, or audit logging.

## Requirements

Install the host prerequisites documented in the repository's `AGENTS.md`:

- the pinned Rust toolchain and Cargo;
- GNU Make, Python 3, and QEMU;
- the Python `cryptography` package for `nxdrv` packaging/signing (already installed in the repository `.venv`);
- Clang plus `rust-lld` for freestanding driver packages;
- OpenSSH `ssh` and `sftp` for device deployment.

For a device connection, start `sshd` on NexusAI OS and provision an SSH administrator key. Pin the device's **host public key** in a `known_hosts` file. No password or private key is included in this extension.

## Install

Install **NexusAI OS Development Tools** from the Extensions view, or type:

```sh
code --install-extension nexusai.nexusai-os-dev
```

The extension runs the tools in the NexusAI OS repository, so clone it and open
its root folder in VS Code:

```sh
git clone https://github.com/oeminaga/nexusai-os.git
```

### In the Antigravity IDE

The Antigravity IDE takes the same package. Use the installer below, or build
the VSIX from source and run:

```sh
antigravity-ide --install-extension nexusai-os-dev-<version>.vsix
```

The separate Antigravity app and the `agy` CLI cannot load extensions; the
installer gives them the shared skills. Tested on macOS in Antigravity IDE 2.10;
the commands that reach a device were not tried there.

Then open the NexusAI OS repository root in the IDE and use the NexusAI OS icon
or the Command Palette, as in VS Code. The [assistant
guide](https://github.com/oeminaga/nexusai-os/blob/main/docs/development/ai-coding-assistants.md#use-nexusai-in-the-antigravity-ide)
has the steps for the IDE's agent, the app and the CLI.

### With support for AI assistants

From the **NexusAI OS repository root**, install this extension plus Claude Code,
Codex, Kimi Code, and Antigravity support using only Python 3:

```sh
python3 tools/install_dev_tools.py
```

Native launchers with the same behavior and options:

- Windows CMD: `tools\install_dev_tools.cmd`
- Windows PowerShell: `powershell -ExecutionPolicy Bypass -File .\tools\install_dev_tools.ps1`
- macOS: `./tools/install_dev_tools.command`
- Linux: `./tools/install_dev_tools.sh`

Windows installation falls back to copied skills when directory symlinks are
unavailable. Use `--copy` to request copies explicitly.

Make is not required to run the installer. Its internal preflight checks the
Rust toolchain/targets/components, Node.js, Python `cryptography`, QEMU,
Clang/`rust-lld`, OpenSSH, the pinned MicroPython tree, and VS Code. Missing
Make is reported as an OS-build requirement but does not block installation;
other missing required checks stop before any changes. Use
`python3 tools/install_dev_tools.py --check` for the installation preflight or
`python3 tools/check_dev_requirements.py` for the strict development check.
`make install-dev-tools` and `make check-dev-tools` are optional wrappers when
Make is available.

The installer is idempotent and uses the existing VSIX without an npm build
step (Node.js 18+ is still required by the shared CLI). It builds the VSIX
automatically only when it is missing. Preview with `--dry-run`, install only
assistant skills with `--skip-vscode`, bypass checks explicitly with
`--skip-requirements`, and remove owned tools with `--uninstall`.

To build and install the extension from source, in `tools/vscode-nexusai`:

```sh
npm ci
npm run verify
code --install-extension nexusai-os-dev-<version>.vsix
```

Open the **NexusAI OS repository root**, not this extension directory, as the VS Code workspace. The NexusAI icon then appears in the Activity Bar. All commands are also available through the Command Palette under `NexusAI OS`.

To load the unpacked development version instead, use VS Code's extension-development host with this directory as the extension, while opening the OS repository in the development-host window.

## Publish a new version

For maintainers. Raise `version` in `package.json` (and in `package-lock.json`,
with `npm install --package-lock-only`), add a `## <version>` section to
`CHANGELOG.md`, and merge to `main` of the public repository. Then push the tag
`extension-v<version>` there: `.github/workflows/publish-extension.yml` tests,
packages and publishes it. A tag starting with `v` would start an OS release
instead. The workflow stores no token; it needs a Trusted Publishing policy on
the Marketplace publisher page.

The same workflow publishes to [Open VSX](https://open-vsx.org), the registry
the Antigravity IDE searches, once this has been done one time:

1. Create an [eclipse.org account](https://accounts.eclipse.org/user/register)
   with your GitHub user name in it. Sign in to open-vsx.org with GitHub, connect
   the Eclipse account under **Settings**, and sign the Publisher Agreement.
2. Generate an access token under **Settings > Access Tokens**. In
   `tools/vscode-nexusai`, create the namespace and upload the first version by
   hand; each command asks for the token:

   ```sh
   npm ci
   npm run package
   npx ovsx create-namespace nexusai
   npx ovsx publish nexusai-os-dev-<version>.vsix
   ```

3. [Claim the namespace](https://github.com/EclipseFdn/open-vsx.org/issues/new/choose)
   and wait until you are its owner.
4. Under **Settings > Trusted Publishers**, register GitHub Actions with owner
   `oeminaga`, repository `nexusai-os`, workflow `publish-extension.yml` and
   environment `vscode-marketplace`.
5. Set the repository variable `OPEN_VSX_PUBLISH` to `true`, then delete the
   access token on open-vsx.org.

Until step 5 the Open VSX job is skipped and the Marketplace job runs alone.

## Device configuration

Set these in user or workspace settings:

```json
{
  "nexusai.device.host": "127.0.0.1",
  "nexusai.device.port": 2222,
  "nexusai.device.user": "admin",
  "nexusai.device.identity": "~/.ssh/nexusai_admin",
  "nexusai.device.knownHosts": "~/.ssh/nexusai_known_hosts"
}
```

For a board, use its IP address and normally port `22`. Host-key verification remains enabled by default. `nexusai.device.insecure` exists only for an isolated lab bench and must not be used on a clinical or shared network.

Paths to the SSH identity and optional driver signing key are configuration only; the extension never reads their contents except by passing the filenames to OpenSSH or `nxdrv.py`. The tools print command arguments, including key **paths**, to the NexusAI OS output channel, but never key material.

## Driver workflow

1. Run **NexusAI OS: New Driver Project**.
2. Choose **EL0 I2C probe** for a sandboxed one-shot driver or **Native EL1 resident/IRQ module** for reviewed privileged code.
3. Choose **C** or **Rust**. Rust projects are `no_std`/`no_main`, use only `core`, and share the C-compatible ABI and NXDRV/NSMF package protocol. The CLI equivalent is `nexusai-os new-driver ... --lang rust` (`c` is the default).
4. Enter the package name, bus/address or IRQ, signed script ID (32..63), and initial manifest version.
5. Edit `driver.c` or `driver.rs`. For I2C hardware, set `WHO_AM_I_REGISTER` and `EXPECTED_ID`; the defaults match only the QEMU `virtual0` fixture.
6. Run **Build Driver Package** to compile without deploying.
7. Set `nexusai.driver.signingKey` or choose the operator Ed25519 private key when prompted.
8. Run **Build, Sign and Deploy Driver**. The extension builds, signs, uploads, reads back and verifies both files, and installs the package through `nxdev`.

Generated metadata lives in `nexusai-driver.json`. Build settings come from that file for generated projects, and from the existing Makefile defaults for the original examples. Keep the source, metadata, and actual hardware binding synchronized. Rebuilding changes the package hash, so sign again and increase `VERSION` before an upgrade. Native modules must be removed before replacement; only one native module can be live.

Native EL1 code is **fully privileged**, not sandboxed. A bug can read or write kernel memory, hang the device, or corrupt the system. The extension displays an explicit warning before creating or deploying it. Use the operator-reviewed driver-key process, not an application signing key.

See `docs/development/loadable-drivers.md` for the package protocol, security model, real-bus setup, and PnP behavior.

## New app with an AI coder

**NexusAI OS: New App from Template, Libraries and Skills** asks for a name,
what the app should do, a GUI template to start from, the Python libraries it
may import and the agent skills to check the device with. The choices come
from the repository (`assets/gui_templates/`, `docs/python_api/`,
`.agents/nexusai/skills/`), so new parts appear without an extension update.

It creates `examples/nxtools/<name>/` with `main.py`, `APP_BRIEF.md`,
`AGENTS.md`, `CLAUDE.md` and `nexusai-app.json`, opens the brief and puts a
one-line prompt on the clipboard. `main.py` is the template with every value
at the default the device itself uses (`assets/gui_templates/defaults.json`,
pinned to the kernel by a host test), with files pointed into the app's
sandbox, so it opens a window before anyone edits it. Paste the prompt into
Claude Code or another coding agent; the agent changes `main.py` to do the
task. The extension writes no app logic and deploys nothing.

**Check App Project** refuses a leftover `{{slot}}` placeholder, a syntax
error, an import the brief does not list and a mistake in `app.profile`. It does not run the app. After
reviewing the result, use **Deploy and Run MicroPython Tool** on the folder.

The same steps without the editor, for a terminal or a coding agent:

```sh
node tools/vscode-nexusai/src/cli.js list-app-parts
node tools/vscode-nexusai/src/cli.js new-app --name car-count \
  --task "count cars passing by" --template counter --lib ui --skill daily-check
node tools/vscode-nexusai/src/cli.js check-app --name car-count
```

`make test-app-new` pushes scaffolded projects to QEMU and runs them.

## Signed Python apps and app.profile

These work on the projects in `examples/nxtools/`:

- **Add app.profile to an App** writes a first `app.profile`: what the device
  does when the startup app closes, crashes or hangs. The reference is
  `docs/development/app-profile.md`.
- **Add a Main to an App** adds one of up to 8 mains that run side by side: a
  `main` line in `app.profile` and a file with `async def main()`. You choose
  what follows when it ends: the app ends, it starts again, or it stays ended.
  The mains take turns on one core, and no core can be chosen. `main.py` runs
  first and must end, so its window loop moves into a main
  (`await app.run_async()`). **Check App Project** checks these files too.
- **Sign Python App** asks for the rights, a script id, a version and two key
  files, and writes `target/nxapps/<name>.py.nsmf`. It passes the keys on by path
  and uploads nothing. The app then has these rights and no others.
- **Deploy Python App** asks first, then uploads the folder, with the manifest
  if there is one. If the app changed after signing, it stops and says so. Start
  the app on the device with `app run <name>`.

An app that reads patient records or sends readings to an EHR must be signed,
and an Admin approves it at the device: `docs/development/app-medical-access.md`.

From a terminal: `new-app-profile`, `add-app-main`, `sign-app` and `push-app`, each
with `--name <name>`.

## Rattle apps (experimental)

Rattle is Anthropic's Rust-like language with contracts and machine-checked
proofs. Apps live in `examples/rattleapps/<name>/`. These commands need Docker:

- **New Rattle App** writes a small app with a contract that already proves.
- **Check Rattle Proofs** checks the source and lists what was shown. The
  module that runs on the device is not covered.
- **Build Rattle App** writes `target/nxapps/<name>.wasm`.
- **Build, Deploy and Run Rattle App** asks first, then pushes over SSH. An app
  that uses files also needs a signed manifest; push that one with `nxdev`.

From a terminal or a coding agent, use `new-rattle-app`, `prove-rattle-app` and
`build-rattle-app` with `--name <name>`. The guide is
`docs/development/rattle-apps.md`.

## Agent workflow files

A workflow file (`<name>.workflow.json` or `<name>.workflow.yaml`) lists steps for the on-device agent; each step calls a tool already on the device. The reference is `docs/development/workflows.md`.

A package (`<name>.nxpackage.json` or `.nxpackage.yaml`) adds tools, skills, workflows, prompts, policies and configured agents as one unit; the reference is `docs/development/packages.md`. **Sign Package** passes the device's config-signing key files on by path and uploads nothing. **Check and Upload Package** uploads; a package that adds more than skills and workflows is installed only after an Admin confirms on the device console. The extension never asks for a device sign-in.

- **New Workflow File** writes a starter file under `examples/nxworkflows/<name>/`.
- **Check Workflow File** runs `nxdev workflow check` on the open file. Saving a workflow file runs the same check and shows a refusal as one error with its `WFnn` code.
- **Check and Deploy Workflow File** asks for confirmation of the target, then runs `nxdev workflow push`. The device lists the publisher as unverified.
- **Run Installed Workflow** runs a workflow by name with optional `key=value` inputs. The device's autonomy mode decides whether it may run.

The packaged JSON Schema gives completion and inline errors for `*.workflow.json`; for `*.workflow.yaml` the same schema is used when the Red Hat YAML extension is installed. The schema is generated (`python3 tools/nxworkflow.py --emit-schema`) and is a convenience: the check is the authority.

The same operations are CLI commands: `new-workflow`, `check-workflow`, `push-workflow`, `run-workflow`.

## Tasks

The extension contributes a `nexusai` task type:

```json
{
  "version": "2.0.0",
  "tasks": [
    {
      "type": "nexusai",
      "task": "build",
      "label": "NexusAI: build",
      "group": {
        "kind": "build",
        "isDefault": true
      }
    },
    {
      "type": "nexusai",
      "task": "test-drivers",
      "label": "NexusAI: test drivers",
      "group": "test"
    }
  ]
}
```

Supported task names are `build`, `run`, `run-hvf`, `test-drivers`, `test-cli`, and `test-nxdev`.

## Development and verification

```sh
npm run lint
npm test
npm run package
```

The unit tests cover argument construction, safety validation, project discovery, process exit handling, assistant integrations, and both driver generators. The full verification command also compiles generated fixtures with the repository's real Clang/`rust-lld`/`nxdrv` toolchain through the shared CLI. Device installation still requires a provisioned QEMU instance or board and is not simulated by the unit tests.

## Claude Code, Codex, and Kimi Code

The package exports the same implementation as the `nexusai-os` CLI (`node src/cli.js` from this directory). Repository skills make these workflows available as `/nexusai-os-dev` in Claude Code, `$nexusai-os-dev` in Codex, and `/skill:nexusai-os-dev` in Kimi Code. The focused skill `nexusai-app` (same three hosts) covers creating, checking and deploying apps, `nexusai-driver` covers loadable C and Rust drivers, `nexusai-models`, `nexusai-model-dev` and `nexusai-ai` cover managing models, converting them and calling them from apps, `nexusai-medical` covers apps with patient data, `nexusai-fleet` covers startup apps, vendor images and device management profiles, `nexusai-workflow` covers writing, checking and deploying workflow files, and `nexusai-rattle` covers Rattle apps and their proofs. An optional Kimi plugin provides namespaced build, driver, test, deployment, and status commands.

See `docs/development/ai-coding-assistants.md` in the OS repository for invocation, plugin installation, and safety rules.
