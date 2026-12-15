# Loadable, plug-and-play drivers

NexusAI OS loads signed native AArch64 driver packages without rebuilding the
OS image. Packages support isolated one-shot EL0 I²C probes and fully
privileged native EL1 resident/IRQ modules. A signed descriptor binds the code
to its execution model, bus, and device address.

Status: feature `driver-modules` is **on by default**. PnP is also on by
default for signed EL0 I²C packages. The flow is QEMU-tested with
`driver-test-device`; physical-board verification is pending. Custom images
built with `--no-default-features` must enable `driver-modules` explicitly.

For a condensed, command-by-command quick start, see
[Feature usage: drivers](feature-usage.md#driver-quick-start).

## Security and execution models

### EL0 one-shot probes

- Each probe runs as a static AArch64 EL0 process with its own address space
  and a 64 KiB NX user stack. No dynamic linker, relocations, TLS, libc, or
  EL1 execution is required.
- The kernel mediates every I²C transfer and checks the module's capability,
  enabled-bus policy, and signed bus/address scope on every call.
- Installation and boot restoration schedule discovery from the main service
  loop; a signed-device connection or an explicit `driver run`/`driver scan`
  launches the probe. Installation itself never enters EL0. A continuously
  present device is not launched repeatedly by PnP.

### Native EL1 resident/IRQ modules

- The loader maps a 2 MiB executable alias at `0x200000000`, zeroes each static
  `PT_LOAD` segment's full `mem_size` (including BSS), copies its `file_size`
  bytes, and resolves `nx_module_init`, `nx_module_poll`, `nx_module_irq`, and
  `nx_module_deinit` from the ELF symbol table. There are no relocations or
  dynamic linking. Segments and exports outside that window are refused.
- `nx_module_init` runs at install and receives the versioned kernel-API table
  declared in `include/nexusai_el1_module.h` (logging, IRQ enable/disable, MMIO
  read/write, monotonic ticks). `poll` runs from the service pump when
  `--resident` is set. With `--irq`, the hardware ISR on core 0 records a
  pending interrupt without calling module code; the service pump invokes
  `irq` later with the kernel address space active and interrupts masked.
  Repeated ticks of the module's one signed IRQ coalesce before delivery.
  IRQ registration uses `try_lock`: if console/install inspection holds the
  driver lock, that tick is skipped instead of deadlocking core 0, and a
  periodic IRQ can be delivered on a later tick. Removal clears any pending
  callback before `deinit` runs.
- **Native code is fully privileged, not a sandbox.** A bug or malicious module
  can read/write kernel memory and hang or corrupt the system. Load only modules
  signed through the operator's reviewed driver-key process. Do not use the
  sandbox application key as a substitute for native-driver review.
- One native module may be live at a time, and live replacement is refused.
  Remove it before installing another version. Removal masks interrupts,
  restores the built-in virtual-timer registration, calls deinit, unmaps the
  alias, and frees its pages.

### Shared package rules

- The 64-byte `NXDRV001` trailer follows the ELF. NSMF signs the entire
  ELF+trailer package, so code and routing cannot be changed independently.
- The manifest must grant `hw-bus`. The active module must also match the
  requested bus and address exactly. Normal `bus enable` ownership/conflict
  rules still apply; a signature never opens a disabled or kernel-owned bus.
- Bad signatures, wrong package hashes, replayed versions, script/app
  collisions, invalid descriptors, out-of-scope transfers, and malformed user
  buffers are refused. Install/remove, PnP setting changes, and transfer
  outcomes are audited without logging sensor payloads.
- Up to eight EL0 drivers, script ids 32..63, 7-bit I²C addresses, and at most
  4 MiB of ELF plus the 64-byte trailer are supported. One native module in the
  `gic` namespace (IRQ IDs 0..1019) has a 2 MiB load window.

## Package protocol

A `.nxdrv` package is exactly one static little-endian AArch64 ELF64 image
followed by this 64-byte trailer. Integer fields are little-endian. Text is
ASCII, NUL-terminated, and zero-padded; unused and reserved bytes must be zero.

| Offset | Size | Field | Required value or meaning |
|---:|---:|---|---|
| 0 | 8 | magic | `NXDRV001` |
| 8 | 24 | name | 1..24 bytes: `a-z`, `0-9`, `_`, `-`; must equal the package filename stem |
| 32 | 4 | script id | 32..63; must equal the NSMF script id |
| 36 | 1 | bus kind | 1 = I²C, 2 = GIC interrupt namespace |
| 37 | 1 | bus-name length | 1..8 |
| 38 | 2 | address | 7-bit I²C address, or IRQ 0..1019 for GIC |
| 40 | 4 | driver ABI | 1 |
| 44 | 8 | bus name | I²C bus such as `i2c1`/`virtual0`, or `gic` |
| 52 | 4 | flags | bit 0 = native EL1, bit 1 = resident poll, bit 2 = IRQ; other bits zero |
| 56 | 8 | reserved | zero |

EL0 packages must use I²C and clear all three flags. Native packages must use
`gic`, set native EL1, and set resident and/or IRQ. `tools/nxdrv.py pack` and
`src/kernel/driver_module.rs` enforce the same canonical encoding; a
non-canonical or unsupported trailer is refused rather than interpreted.

The companion `.nsmf` is the 116-byte NSMF v1 manifest from
`tools/sign_sandbox_manifest.py`:

| Offset | Size | Field | Required value or meaning |
|---:|---:|---|---|
| 0 | 4 | magic | `NSMF` |
| 4 | 2 | format version | 1 |
| 6 | 2 | reserved | zero |
| 8 | 4 | manifest version | strictly increasing per script id; prevents rollback |
| 12 | 4 | script id | must equal the trailer script id |
| 16 | 4 | capability bits | `hw-bus` is required |
| 20 | 32 | package hash | SHA-256 of every ELF+trailer byte |
| 52 | 64 | signature | Ed25519 over SHA-256 of bytes 0..51 |

The device checks the signature against the provisioned sandbox public key at
install and again at restoration. Changing code, the descriptor, or the
manifest requires a new signature and a higher manifest version.

## Build and sign an EL0 I²C probe

The C example in `examples/nxdrivers/virtual_probe/` uses the freestanding ABI
in `include/nexusai_rtos.h`. The `no_std` Rust example in
`examples/nxdrivers/rust_probe/` uses the same syscall ABI and NXDRV protocol;
there is no separate Rust driver package format. Build either ELF and append
its descriptor:

```bash
# C
make -C examples/nxdrivers/virtual_probe package \
  NAME=virtual-probe SCRIPT_ID=40 BUS=virtual0 ADDRESS=0x48 VERSION=1

# Rust (core only, no_std/no_main, pinned rustc + rust-lld)
make -C examples/nxdrivers/rust_probe package
```

These produce `target/nxdrivers/virtual-probe.nxdrv` and
`target/nxdrivers/rust_probe/rust-probe.nxdrv`. The default bus is the QEMU-only
`virtual0` fixture. For a real header device, use its enabled bus name, for
example `i2c1`, and its actual 7-bit address.

Sign with the operator-provisioned sandbox key:

```bash
make -C examples/nxdrivers/virtual_probe sign \
  NAME=virtual-probe SCRIPT_ID=40 VERSION=1 KEY=<operator-ed25519.pem>
make -C examples/nxdrivers/rust_probe sign KEY=<operator-ed25519.pem>
```

The matching public key must already be installed as
`nexusai-ops/keys/sandbox.pub.raw`, as for signed Wasm apps. Rebuilding or
changing the descriptor changes the package hash, so sign again and increment
`VERSION`. `tools/nxdrv.py pack|sign|verify` exposes the individual steps.

## Build a native resident/IRQ module

`examples/nxdrivers/native_irq/` (C) and `examples/nxdrivers/rust_native_irq/`
(`no_std` Rust) export the same native lifecycle symbols and link at the
required alias. Build and sign either with the same `hw-bus` grant:

```bash
make -C examples/nxdrivers/native_irq package
make -C examples/nxdrivers/native_irq sign KEY=<operator-ed25519.pem>
$NXDEV driver push native-irq target/nativeirq/native-irq.nxdrv \
  --manifest target/nativeirq/native-irq.nsmf --run
$NXDEV driver remove native-irq

make -C examples/nxdrivers/rust_native_irq package
make -C examples/nxdrivers/rust_native_irq sign KEY=<operator-ed25519.pem>
$NXDEV driver push rust-native-irq \
  target/nxdrivers/rust_native_irq/rust-native-irq.nxdrv \
  --manifest target/nxdrivers/rust_native_irq/rust-native-irq.nsmf --run
$NXDEV driver scan gic
$NXDEV driver remove rust-native-irq
```

Only one native module may be live, so remove the C module before pushing the
Rust one. Both packages use `--native-el1 --resident --irq`. `nx_module_poll`
runs from the service pump, IRQ 27 exercises delivery, and removal logs deinit.
The examples use the pinned Rust toolchain's `rust-lld` and no external runtime.
When adapting their build files, keep the EL0 `start.o` on the link command and
keep every native lifecycle export rooted with `EXTERN`; otherwise dead-code
elimination can produce an ELF with no entry code or missing lifecycle symbols.
Do not strip the ELF symbol table before packaging. The toolchain tests check
entry points, loadable segments and required symbols in addition to the trailer.
**Rust does not reduce native EL1 privilege:** a native Rust module can corrupt
or hang the kernel just like C and requires the same reviewed signing process.

## Generate a new C or Rust project

The VS Code **NexusAI OS: New Driver Project** command prompts for C or Rust,
execution model, signed bus/address and lifecycle. The same scaffolder is
available from the CLI; C remains the default and `--lang rust` selects Rust:

```bash
nexusai-os new-driver --name my-probe --kind el0-i2c \
  --bus virtual0 --address 0x48 --script-id 46 --lang rust
nexusai-os new-driver --name my-native --kind native-el1 \
  --bus gic --address 27 --script-id 47 --resident --irq --lang rust
```

Generation is local only: it never signs, uploads or installs anything. Edit
`driver.rs` (or `driver.c`), then use **Build Driver Package** and **Build, Sign
and Deploy Driver**, or the Makefile/`nxdev` commands above. Generated metadata
in `nexusai-driver.json` must stay synchronized with the source's bus/address.

## Install and use with PnP

For a real I²C device, first enable its operator-approved bus and connect the
device. For example, on a board profile that exposes `i2c1`:

```text
bus enable i2c1
```

Then deploy the package and manifest over the existing authenticated `nxdev`
connection:

```bash
$NXDEV driver push virtual-probe target/nxdrivers/virtual-probe.nxdrv \
  --manifest target/nxdrivers/virtual-probe.nsmf
$NXDEV driver list
$NXDEV driver pnp status
$NXDEV driver run virtual-probe
```

For the Rust probe, use the same flow with its package and manifest instead:

```bash
$NXDEV driver push rust-probe target/nxdrivers/rust_probe/rust-probe.nxdrv \
  --manifest target/nxdrivers/rust_probe/rust-probe.nsmf
$NXDEV driver run rust-probe
```

`push` uploads both files, reads them back for verification, and runs
`driver install`. Installation only registers the signed driver; PnP probes its
bus/address on the next main-service-loop pass, after the install command and
its FS/SSH call stack have returned. `--run` is optional and requests an
additional manual run. At boot, `/opt/nxdrivers` is restored only after the
trust anchor and enabled-bus policy are available, followed by the same
automatic discovery from the main loop.

PnP polls signed candidate addresses every two seconds from the main service
loop. It probes **only addresses declared by installed signed packages**, not
every I²C address. A connection edge launches the matching EL0 probe once;
continuous presence causes no repeat launches, and an observed disconnect
rearms the next connection. Background probe stdout is captured and discarded
so it cannot corrupt an SSH exec or SFTP stream; the kernel's structured PnP
launch/exit note remains visible. Manual runs keep module output. A
disabled/missing bus leaves the driver installed and discovery retries after
the bus is enabled. An I²C acknowledgement proves
only that something answered: the probe must verify the expected device ID and
refuse a mismatch before using the device.

```text
driver pnp status       # enabled state, present devices, polls/launches/errors
driver pnp off          # RAM-only opt-out
driver pnp on           # re-enable and rediscover
```

The setting returns to **on** at boot. PnP never downloads packages or accepts
unsigned code. Its automatic hotplug lifecycle currently covers signed EL0
I²C probes; native EL1 init/poll/IRQ starts at installation instead. USB, PCI,
HDMI, storage, and NXSS sensors retain their own built-in enumeration or
confirmation flows—this is not a claim of universal driver matching for every
bus.

On the device console the complete manual command set is:

```text
driver install virtual-probe
driver list
driver scan virtual0       # probe signed candidates on this bus now
driver run virtual-probe
driver pnp status
driver remove virtual-probe
driver restore
```

`driver scan` uses the same signed-address-only rule and runs each matching
present probe once for that command. `driver remove` revokes the EL0 script
capability and forgets its connection state. Native removal additionally calls
`deinit` and unmaps the module.

## Driver I/O ABI

`include/nexusai_rtos.h` provides `nx_i2c_request` and `nx_i2c_xfer` (syscall
417). A request names the bus, 7-bit address, up to three write bytes, and up
to 256 read bytes. The kernel validates the request and every pointer through
the page-table-aware `uaccess` path, checks the signed descriptor and `hw-bus`
grant, then performs the transaction through the normal bus gate.

Write-only, read-only, and short write/repeated-start read forms are supported.
A negative return is an errno-style refusal; a nonnegative return is the number
of bytes read. See `examples/nxdrivers/virtual_probe/driver.c`.

## Troubleshooting and upgrades

- **Sandbox signing trust anchor is missing:** provision the matching
  `sandbox.pub.raw`, then reinstall or `driver restore`.
- **I²C probe failed / deferred:** check `bus list`, bus ownership, wiring and
  the signed bus name. PnP does not bypass the bus gate.
- **No matching installed module found:** check the exact 7-bit address in the
  descriptor and whether the device acknowledges it.
- **Package hash/signature differs:** sign the exact uploaded `.nxdrv`; do not
  edit or rebuild it after signing.
- **Replay/rollback refusal:** increment the NSMF manifest version.
- **Native module already live:** `driver remove <name>` before upgrading.
- **NSMF v1 is malformed on a hybrid-only image:** the current `nxdrv.py`
  signer produces v1 Ed25519 manifests. Use a deliberate N-1 migration image
  built with `NEXUSAI_ALLOW_CLASSICAL=1` for this legacy flow; never enable that
  override to bypass production policy. Hybrid NSMF v2 driver signing and
  ML-DSA trust provisioning must be used when that tooling is available.
- **Probe runs but rejects the device:** verify its device ID, voltage and
  wiring; an address acknowledgement alone is not identification.

For an EL0 upgrade, keep the same name and script id, increment the manifest
version, and push again. Installation rearms PnP for the new package. For a
native upgrade, remove the live module first. `driver pnp status` and the audit
log provide launch and refusal evidence without recording sensor payloads.

## Verification

```bash
make test-nxdrv         # descriptor/parser/registry/PnP policy + package/signature tests
make test-driver-e2e    # three boots: key provision, automatic deploy/probe,
                        # opt-out, unplug/replug, scoped I/O, native lifecycle,
                        # bad-signature refusal and boot restoration
```

The end-to-end test builds the OS first, then compiles and signs C and Rust
modules while that OS is running. It verifies that a push without `--run` still
probes, continuous presence does not relaunch, reconnect does relaunch, native
IRQs remain safe across sustained SFTP read-backs, and restored packages
rediscover after reboot. Its kernel build sets `NEXUSAI_ALLOW_CLASSICAL=1` only
for the legacy NSMF v1 fixture; production signature policy is unchanged.
Physical-board verification remains pending. `STATE_DIR` selects an independent
disk/key/log directory for parallel runs; pair it with `CARGO_TARGET_DIR` and
set `KERNEL_ELF` to the matching binary so two gates never share build artifacts
or `.state/driver-test.img`.

## Public driver library and publisher review

`drivers/catalog.json` and `tools/driver_catalog.py` generate the downloadable
library at `docs/site/drivers.html`. Current entries are unsigned QEMU samples;
sign them with the destination device's publisher key before deployment.
Publisher-reviewed entries additionally carry an NSMF manifest and an Ed25519
review certificate bound to the exact package, evidence and targets. See
`docs/development/driver-certification.md` and run `make test-driver-library`.
This technical review is not regulatory certification.
