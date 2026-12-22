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

## Create an EL0 I2C driver

Use this for a sandboxed one-shot probe whose I2C transfers are mediated and
scope-checked by the kernel:

```bash
node tools/vscode-nexusai/src/cli.js new-driver \
  --name my-probe --kind el0-i2c --bus virtual0 --address 0x48 \
  --script-id 40 --version 1
```

Use `virtual0` only for the QEMU fixture. For hardware, use the enabled bus
and actual 7-bit address. Then edit `driver.c`: set the device-ID register and
expected ID, and implement the required transactions. Keep
`nexusai-driver.json` and the C binding synchronized.

Build without deploying:

```bash
node tools/vscode-nexusai/src/cli.js build-driver --name my-probe
```

The CLI refuses invalid names, bus/address ranges, script IDs outside 32..63,
and overwrites. Artifacts go to `target/nxdrivers/<project_directory>/`.

## Create a native EL1 driver

Native EL1 code is **fully privileged kernel code, not a sandbox**. It can
corrupt memory, hang the device, and bypass process isolation. Create it only
when the user requested native resident/IRQ behavior. State this risk and use
the operator-reviewed driver-key process. Do not substitute an application
signing key.

```bash
node tools/vscode-nexusai/src/cli.js new-driver \
  --name my-native --kind native-el1 --bus gic --address 27 \
  --script-id 45 --version 1 --resident --irq
```

`--resident` and `--irq` are independently selectable, but at least one is
required. Build with `build-driver`. Remove a live native module before an
upgrade; live replacement is refused.

## Sign and deploy only with confirmation

Local build and test commands are safe to run. Signing uses an operator-owned
private-key **path**; never read, print, copy, or commit the key contents.

```bash
node tools/vscode-nexusai/src/cli.js sign-driver \
  --name my-probe --key /path/to/operator-ed25519.pem
```

After every package change, sign again and increase the manifest version for
an upgrade. Before any real device installation, confirm the target host and
the exact package with the user. An explicit deployment command from the user
is that confirmation; otherwise ask. Never enable `--insecure` except for an
explicit isolated-lab request.

Deploy through the authenticated, host-key-checked `nxdev` path, with global
options before the subcommand:

```bash
python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts \
  driver push my-probe target/nxdrivers/my_probe/my-probe.nxdrv \
  --manifest target/nxdrivers/my_probe/my-probe.nsmf
```

For MicroPython, use `nxdev tool push <name> <file-or-directory> --run`.
Uploads are read back and verified by default. Do not bypass signatures,
`hw-bus` scope, enabled-bus ownership, filesystem ACLs, RBAC, or audit logging.

## Create a MicroPython app from a template

An app is assembled from parts the repository ships: a GUI template, Python
libraries and agent skills. List them, then create the project:

```bash
node tools/vscode-nexusai/src/cli.js list-app-parts
node tools/vscode-nexusai/src/cli.js new-app --name car-count \
  --task "count cars passing by" --template counter --lib ui --skill daily-check
```

This writes `examples/nxtools/<name>/`. Read its `AGENTS.md` and
`APP_BRIEF.md`, then change `main.py` to do the task. `main.py` starts as the
template at the device's own defaults; use only the modules the brief lists
and read their page under `docs/python_api/` first. After every edit run:

```bash
node tools/vscode-nexusai/src/cli.js check-app --name car-count
```

It refuses a leftover placeholder, a syntax error and an unlisted import. It
does not run the app. Deploy with `python3 tools/nxdev.py ... tool push <name>
examples/nxtools/<name>/ --run` only after the user confirmed the target, as
for a driver.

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
