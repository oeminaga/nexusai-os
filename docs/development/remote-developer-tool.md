# Remote development with `nxdev`

`tools/nxdev.py` is the developer workflow for a running NexusAI OS device. It
uses the existing authenticated SSH/SFTP service over Ethernet; no additional
listener, debug protocol, host Python package, or device agent is required.

It can:

- upload a MicroPython tool to `/sandbox/<name>/` and run it;
- upload a Wasm app and its optional signed capability manifest to
  `/opt/nxapps/`, then run and inspect it;
- push and pull individual files or directories, with upload read-back
  verification by default;
- open an interactive console or execute one console command;
- install, list and remove signed NXDRV driver packages;
- check, push, run and remove workflow files and agent packages
  (`docs/development/workflows.md`, `docs/development/packages.md`);
- show, set, get, and unset persisted `nexusos-agent` configuration.

The tool deploys sandboxed apps and signed NXDRV driver packages. Built-in
kernel/Rust driver changes still require a rebuilt, signed OS image and the
normal update path. This is not a GDB stub and does not bypass application
capabilities, driver scopes, filesystem ACLs, RBAC, or audit logging.

## 1. Prepare the device and host

On the device, find its address and start SSH from the local console:

```text
net status
sshd start
sshd status
```

Use the device's provisioned SSH admin key. `nxdev` deliberately requests
public-key authentication and does not accept a password on its command line.
Key provisioning is described in `docs/security/KEY_ROLES.md` and
`docs/security/PRODUCTION_GATE_CHECKLIST.md`.

Pin the provisioned **host public key** in a `known_hosts` file. For a board on
port 22:

```text
192.168.1.50 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA...
```

For QEMU forwarded to host port 2222:

```text
[127.0.0.1]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA...
```

The examples below use this connection prefix:

```bash
NXDEV="python3 tools/nxdev.py --host 192.168.1.50 --port 22 \
  --user admin --identity $HOME/.ssh/nexusai_admin \
  --known-hosts $HOME/.ssh/nexusai_known_hosts"
```

For QEMU, use `--host 127.0.0.1 --port 2222` instead. Global connection options
come before the subcommand.

```bash
$NXDEV status
```

Strict host-key checking is the default. `--insecure` disables it only for an
isolated lab bench; it prints a warning and should never be used on a clinical
or shared network.

## 2. Push and debug a MicroPython tool

A single file becomes `/sandbox/probe/main.py`:

```bash
$NXDEV tool push probe ./probe.py --run
```

Or push a directory containing `main.py` and supporting files:

```bash
$NXDEV tool push probe ./probe/ --run
$NXDEV tool run probe
$NXDEV tool list
```

`python run /sandbox/probe/main.py` automatically activates the app's sandbox.
The upload is downloaded again and compared with the local bytes before
`--run` starts it. A Python traceback or load failure returns a nonzero host
exit status.

## 3. Push and debug a Wasm app

Build the app using the existing app toolchain:

```bash
make app-build APP=examples/nxapps/hello
```

Deploy the unsigned app with no capabilities and run it with arguments:

```bash
$NXDEV app push hello target/nxapps/hello.wasm --run -- alpha beta
$NXDEV app list
$NXDEV app info hello
$NXDEV app run hello -- --exit 7   # nxdev also exits 7
```

To grant capabilities, sign the exact module and deploy the manifest beside it:

```bash
make app-sign APP=hello KEY=<operator-ed25519.pem> PQ_KEY=<operator-mldsa65.pem> \
  SCRIPT_ID=40 VERSION=1 CAPS=fs-read,fs-write
$NXDEV app push hello target/nxapps/hello.wasm \
  --manifest target/nxapps/hello.nsmf --run
```

Rebuilding the module changes its hash, so it must be re-signed. A bad or stale
manifest fails closed; `nxdev` never strips a manifest to make an app run. See
`docs/development/rust-apps.md` for sandbox limits and the signing trust root.

## 4. Push native driver modules

Build and sign the static AArch64 driver package, then install it without an OS
rebuild:

```bash
make -C examples/nxdrivers/virtual_probe package
make -C examples/nxdrivers/virtual_probe sign KEY=<operator-ed25519.pem>
$NXDEV driver push virtual-probe target/nxdrivers/virtual-probe.nxdrv \
  --manifest target/nxdrivers/virtual-probe.nsmf
$NXDEV driver pnp status
$NXDEV driver scan virtual0
$NXDEV driver list
```

The descriptor and manifest bind the code to its bus and address. PnP probes
signed EL0 I²C candidates automatically after install, boot restoration and
connection edges; `--run` is an optional extra manual probe. `driver pnp off`
on the device (or `$NXDEV driver pnp off`) is a RAM-only opt-out, and `on`
rediscovers. Out-of-scope transfers are refused even when the module has a
valid `hw-bus` grant. See `docs/development/loadable-drivers.md` for the exact
protocol, PnP lifecycle, security model and real-bus setup.
For a resident/IRQ module, the lifecycle is install → poll/IRQ → deinit/unmap:

```bash
make -C examples/nxdrivers/native_irq package
make -C examples/nxdrivers/native_irq sign KEY=<operator-ed25519.pem>
$NXDEV driver push native-irq target/nativeirq/native-irq.nxdrv \
  --manifest target/nativeirq/native-irq.nsmf --run
$NXDEV driver scan gic
$NXDEV driver remove native-irq
```

Native EL1 code is fully privileged and is not sandboxed. One native module may
be live at a time; remove it before installing a new version.

## 5. Files, logs, commands, and configuration

```bash
$NXDEV push ./fixtures /sandbox/probe/fixtures
$NXDEV pull /var/log/console.log ./console.log
$NXDEV exec 'app list'
$NXDEV shell

$NXDEV config show
$NXDEV config set debug.network verbose
$NXDEV config get debug.network
$NXDEV config unset debug.network
```

Generic uploads are restricted to the existing developer-writable roots:
`/sandbox`, `/opt/nxapps`, `/opt/nxdrivers`, `/opt/nxskills`, `/var`, `/rec`,
and `/videos`.
Device ACLs still apply. Remote paths must be absolute ASCII paths without
spaces, traversal, or control characters. Uploads reject symbolic links and
non-regular files. `--no-verify` is available for constrained benches but is
not recommended.

An interactive `shell` can end with OpenSSH status 255 after a normal device
`exit`, because the device's interactive shell closes without an exit-status
message. One-command `exec` and the structured `tool`/`app`/`config` commands
do not have that ambiguity. The device currently returns SSH transport success
for generic console commands, so use the structured run commands when the
application's exit result matters.

## 6. Tests

```bash
make test-nxdev        # host tests; no network or third-party packages
make test-nxdev-e2e    # real QEMU OS, strict host-key checking, Python + Wasm
make test-driver-e2e   # signed native EL0 drivers deployed without OS rebuild
```

The end-to-end test builds `examples/nxapps/hello`, provisions throwaway test
identities under `.state/`, and exercises deployment, execution, file
round-trips, application exit propagation, and configuration over real
SSH/SFTP connections.

## 7. Visual Studio Code

`tools/vscode-nexusai/` packages these workflows as a local VS Code extension.
It adds kernel build/QEMU/test commands, EL0 and native EL1 driver project
scaffolding, NXDRV build/sign/deploy commands, MicroPython deployment, device
status and an interactive `nxdev` console. Device authentication and signing
still use the provisioned keys and strict host-key checking described above;
the extension does not add a device service or bypass any security policy.

See `tools/vscode-nexusai/README.md` for installation, settings and packaging.
Claude Code, Codex and Kimi Code expose the same workflows through the shared
skill and CLI documented in `docs/development/ai-coding-assistants.md`.
