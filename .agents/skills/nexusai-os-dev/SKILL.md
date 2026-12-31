---
name: nexusai-os-dev
description: Develop NexusAI OS kernel features, build and test the OS in QEMU, create signed EL0 I2C or native EL1 drivers, and deploy MicroPython apps or NXDRV packages with nxdev. Use for NexusAI kernel, driver, QEMU, embedded bus, signing, or device-development requests.
---

# NexusAI OS development

Work in the NexusAI OS repository root. Use the repository's real Makefile,
`tools/nxdrv.py`, `tools/nxdev.py`, and the shared CLI in
`tools/vscode-nexusai/src/cli.js`; do not recreate package descriptors,
deployment protocols, or driver templates from memory.

## Read and inspect first

1. Read `AGENTS.md` and any nested `AGENTS.md` that applies.
2. For driver work, read `docs/development/loadable-drivers.md`. For remote
   work, also read `docs/development/remote-developer-tool.md`.
3. Run `git status --short` and preserve existing modified and untracked work.
4. Check the host when prerequisites are uncertain:

   ```bash
   node tools/vscode-nexusai/src/cli.js doctor
   ```

The CLI is dependency-free Node.js. `nxdev` uses Python's standard library and
OpenSSH. `nxdrv` packaging/signing needs Python `cryptography`; the repository
`.venv` is preferred when present.

## Add or change a kernel feature

1. Identify the existing module and feature-flag taxonomy before editing.
   Hardware/product behavior stays behind the established Cargo features.
   Put pure policy or parsing in a host-testable leaf rather than duplicating
   it in a host-side script.
2. Follow `no_std` conventions on the device. Do not add dependencies without
   confirming they already exist and are `no_std` compatible.
3. Extend the existing host test crate that mounts the real module. Add or
   update a QEMU scenario when the behavior crosses the console, hardware,
   syscall, or service boundary.
4. Build and run the targeted checks. Typical commands are:

   ```bash
   make build
   node tools/vscode-nexusai/src/cli.js test-drivers  # driver changes
   make test-cli                                   # CLI/storage changes
   ```

   The full host suite uses the host tuple, never the bare-metal default:

   ```bash
   cargo test --locked --target "$(rustc -vV | sed -n 's/^host: //p')" --tests
   ```

5. Run the matching end-to-end QEMU target when available. Do not call a
   board path board-verified without actual board evidence.

## Loadable drivers

To create, build, sign, deploy or debug a loadable driver (C or Rust,
`examples/nxdrivers/`, `.nxdrv`), read and follow
`.agents/skills/nexusai-driver/SKILL.md`. Native EL1 modules are
fully privileged kernel code, not a sandbox.

## Reach a device only with confirmation

Confirm the target host with the user before any change to a device; an
explicit deployment command is that confirmation. Use the authenticated,
host-key-checked `tools/nxdev.py`, never `--insecure` except for an explicit
isolated-lab request, and never read, print, copy or commit a private key. Do
not bypass signatures, `hw-bus` scope, enabled-bus ownership, filesystem ACLs,
RBAC, or audit logging.

## Apps

To create, change, check or deploy an app (MicroPython in
`examples/nxtools/`, Rust/WebAssembly in `examples/nxapps/`), read and follow
`.agents/skills/nexusai-app/SKILL.md`.

## Models and AI functions

- Load, switch, stage or diagnose models: `.agents/skills/nexusai-models/SKILL.md`.
- Convert, quantize or train a model: `.agents/skills/nexusai-model-dev/SKILL.md`.
- Call a model from an app: `.agents/skills/nexusai-ai/SKILL.md`.

## Patient data and device management

- Apps that read patient records or send readings: `.agents/skills/nexusai-medical/SKILL.md`.
- Startup app, `app.profile`, vendor images, management profiles, Bluetooth
  policy: `.agents/skills/nexusai-fleet/SKILL.md`.
- A picture with detector results: `.agents/skills/nexusai-vision-gui/SKILL.md`.

## Agent workflow files

To write, check or deploy a workflow file for the on-device agent
(`*.workflow.json` / `*.workflow.yaml`), read and follow
`.agents/skills/nexusai-workflow/SKILL.md`.

## Rattle apps

To write, prove, build or deploy an app in Rattle (`.rt` and `.antt` files,
`examples/rattleapps/`), read and follow
`.agents/skills/nexusai-rattle/SKILL.md`.

## Finish with evidence

Run the tests covering the actual change and inspect their output. For driver
packaging, the minimum host gate is:

```bash
make test-nxdrv
```

For SSH/SFTP deployment changes, run `make test-nxdev`; for the full signed
EL0/EL1 QEMU lifecycle, run `make test-driver-e2e`. For the shared CLI and
assistant integrations, run `npm ci && npm run verify` from
`tools/vscode-nexusai`.

Report what changed, which tests passed, and what remains unverified. Never
claim production readiness, regulatory certification, or physical-board
verification from a host or QEMU result.
