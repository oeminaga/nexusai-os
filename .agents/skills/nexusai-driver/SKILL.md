---
name: nexusai-driver
description: Create, change, build, sign, deploy and debug a loadable driver for NexusAI OS in C or Rust - a sandboxed EL0 I2C probe or a native EL1 module with polling or interrupts (examples/nxdrivers, .nxdrv packages). Use for "write a driver for ..." requests, adding support for an I2C chip or sensor from its datasheet, or a driver the device refuses, does not find or does not start.
---

# Drivers for NexusAI OS

Work in the NexusAI OS repository root. A loadable driver is a small signed
package, installed on a running device over SSH without rebuilding the OS.

Read `docs/development/loadable-drivers.md` before writing one. It is the
reference for the package format, the driver calls, plug and play and the
refusals. Never write a package trailer, a manifest or a build file by hand:
the tools below make them.

## Pick the kind

| The request needs | Make |
| --- | --- |
| To identify an I2C chip and read or set it when it is connected | EL0 I2C driver (the default) |
| Steady polling, an interrupt, or memory-mapped registers | Native EL1 module |
| I2C or SPI from an app with a window | No driver: Python `machine.I2C` / `machine.SPI` (`docs/python_api/machine.md`), skill `nexusai-app` |
| A sensor whose own firmware can be changed | NXSS firmware, skill `nxss-sensor` |
| USB, PCI, display, storage or network hardware | A kernel driver in `src/drivers/`, skill `nexusai-os-dev` |

What a loadable driver cannot do:

- An EL0 driver runs once per connection and exits. It has no loop in the
  background, and its output is discarded when plug and play starts it.
- There is no loadable SPI driver. An EL0 driver reaches only the one I2C bus
  and address it is signed for: up to 3 bytes written and up to 256 read in
  one transfer.
- A driver has no path to the patient-monitoring values or alarms.

If the request needs one of these, say so instead of working around it.

**Native EL1 code is fully privileged kernel code, not a sandbox**, in Rust as
in C. It can corrupt memory or hang the device. Make one only when the user
asked for that behaviour or it cannot be done at EL0, and state this risk.

## 1. Create the project

Look at `examples/nxdrivers/` first. Ask for, or take from the datasheet or
schematic, the bus, the 7-bit address and the ID register with its expected
value. Never guess them: a wrong register write can damage hardware.

```bash
node tools/vscode-nexusai/src/cli.js new-driver \
  --name my-probe --kind el0-i2c --bus virtual0 --address 0x48 \
  --script-id 40 --version 1 --lang c

node tools/vscode-nexusai/src/cli.js new-driver \
  --name my-native --kind native-el1 --bus gic --address 27 \
  --script-id 45 --version 1 --resident --irq --lang rust
```

- `--lang` is `c` (default) or `rust`.
- `virtual0` exists only in the QEMU test build. On a board use the bus name
  `bus list` prints, such as `i2c1`. Only the Orange Pi 5B has header buses
  today; other boards list none.
- `--script-id` is 32 to 63 and unique on the device, Wasm apps included.
- For a native module `--address` is the interrupt number, and `--resident`,
  `--irq` or both are required.

The project is `examples/nxdrivers/<name>/`, with `-` in the name turned into
`_`. An existing project is never overwritten.

## 2. Write the driver

Edit `driver.c` or `driver.rs`. The calls are declared in
`include/nexusai_rtos.h` (EL0) and `include/nexusai_el1_module.h` (native);
use nothing else. There is no libc and no Rust `std`.

- Read the device ID first and stop on a mismatch. An acknowledged address
  proves only that something answered.
- Check every return value; a negative one is a refusal or a bus error.
- Keep the bus and address in the source equal to `nexusai-driver.json`.
- Cite the datasheet section for each register, and mark a value you could
  not confirm.
- Native: keep `poll` and `irq` short and never wait in them, undo everything
  in `deinit`, and keep the generated linker script and symbol table.

## 3. Build and test on the host

```bash
node tools/vscode-nexusai/src/cli.js build-driver --name my-probe
```

Run it after every edit. The package goes to
`target/nxdrivers/<project_directory>/`. It proves the code compiles and the
package is well formed, not that the driver works with the chip.
`make test-nxdrv` checks the driver tooling, and `make test-driver-e2e` runs
the example drivers in QEMU; neither tests a new driver's own logic.

## 4. Sign and deploy only with confirmation

Signing uses the operator's private key by **path**. Run it only on request,
and never read, print, copy or commit the key.

```bash
node tools/vscode-nexusai/src/cli.js sign-driver \
  --name my-probe --key /path/to/operator-ed25519.pem
```

Sign again after every build, with a higher version for an upgrade. Before
installing, confirm the target host and the exact package with the user; an
explicit request to deploy to a named device is that confirmation. Global
options come before the subcommand:

```bash
python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts \
  driver push my-probe target/nxdrivers/my_probe/my-probe.nxdrv \
  --manifest target/nxdrivers/my_probe/my-probe.nsmf
```

The operator enables a header bus on the device first (`bus enable i2c1`).
Plug and play then starts an EL0 driver when its chip answers;
`driver run <name>` starts it by hand and shows its output. Remove a live
native module (`driver remove <name>`) before installing a new version.

Never use `--insecure` except for an explicit isolated-lab request. Never
build with `NEXUSAI_ALLOW_CLASSICAL=1` to get past a signature refusal unless
the user asked for a lab image; report the refusal instead.

## When it does not work

Start with `driver list`, `driver pnp status` and `bus list` on the device,
then the troubleshooting list in `docs/development/loadable-drivers.md`. Do
not weaken signatures, the signed bus and address, or the bus policy.

## Finish with evidence

Report the files written, the build result, whether the package was signed or
installed, and where the driver ran (QEMU or which board and chip). State what
was not tested. Never claim production readiness, certification or
physical-board verification from a host or QEMU result.
