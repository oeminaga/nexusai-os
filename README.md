# NexusAI OS

[![CI](https://github.com/oeminaga/nexusai-os/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/oeminaga/nexusai-os/actions/workflows/ci.yml)
[![Security Nightly](https://github.com/oeminaga/nexusai-os/actions/workflows/security-nightly.yml/badge.svg)](https://github.com/oeminaga/nexusai-os/actions/workflows/security-nightly.yml)
[![Compliance](https://github.com/oeminaga/nexusai-os/actions/workflows/compliance.yml/badge.svg)](https://github.com/oeminaga/nexusai-os/actions/workflows/compliance.yml)
[![License: GPL-2.0-only](https://img.shields.io/badge/license-GPL--2.0--only-blue.svg)](LICENSE)
[![SBOM](https://img.shields.io/badge/SBOM-SPDX%202.3%20%2B%20CycloneDX%201.5-blue.svg)](tools/compliance/generate_sbom.sh)
[![Fuzz Nightly](https://github.com/oeminaga/nexusai-os/actions/workflows/fuzz-nightly.yml/badge.svg)](https://github.com/oeminaga/nexusai-os/actions/workflows/fuzz-nightly.yml)
[![Website](https://github.com/oeminaga/nexusai-os/actions/workflows/pages.yml/badge.svg)](https://oeminaga.github.io/nexusai-os/)

[![Rust 1.95](https://img.shields.io/badge/rust-1.95.0-orange.svg?logo=rust)](rust-toolchain.toml)
[![no_std](https://img.shields.io/badge/no__std-bare%20metal-informational.svg)](Cargo.toml)
[![Platform: AArch64](https://img.shields.io/badge/platform-AArch64%20%7C%20RK3588%20%7C%20QEMU-lightgrey.svg)](docs/site/get-started.html)
[![Post-quantum](https://img.shields.io/badge/crypto-ML--KEM--768%20%2B%20ML--DSA--65-8A2BE2.svg)](docs/compliance/CRYPTO_MODULE_STATEMENT.md)
[![Last commit](https://img.shields.io/github/last-commit/oeminaga/nexusai-os.svg)](https://github.com/oeminaga/nexusai-os/commits/main)
[![Issues](https://img.shields.io/github/issues/oeminaga/nexusai-os.svg)](https://github.com/oeminaga/nexusai-os/issues)
[![Stars](https://img.shields.io/github/stars/oeminaga/nexusai-os.svg?style=social)](https://github.com/oeminaga/nexusai-os/stargazers)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)

**An operating system for AI devices.** It boots
straight on the board with no Linux underneath, runs language models on the
device, and brings its own console, GUI, Python, networking and security in
one binary.

![The model answering, the agent running a plan, the editor's Ask AI, apps, monitoring screens, 3D views and Python](docs/site/media/readme-ai-board.gif)

*One minute of NexusAI OS. On an Orange Pi 5B with no cloud call: the model
answers at 19 tokens per second, the agent turns a sentence into a plan and
runs it, and the editor's Ask AI writes a function you accept and run. Then,
in QEMU: apps from one typed sentence, monitoring screens with simulated
data, 3D views and Python. The full recordings are
[further down](#watch-it-run).*

## Try it in five minutes, without a board

You need Rust, QEMU and a clone of this repository. On macOS,
`make deps-macos-install` installs what is missing.

```bash
make run
```

A display window opens and the console stays in your terminal. Type:

```text
help                          the commands
monitor icu_bedside demo      a monitoring screen with simulated data
write a gui calculator app    a working app from one sentence, no model needed
python print(2 ** 10)         Python on the device
```

Press Ctrl+C in the terminal to stop.

## What you get

- **Language models on the device.** Qwen2.5 1.5B answers at about 19 tokens
  per second on an RK3588 board, using its NPU. A smaller model plans agent
  tasks and a coder model writes scripts and GUIs. The Orange Pi 5 Plus also
  runs Qwen3-4B, at about 7 tokens per second. A remote endpoint is optional,
  never required.
- **An agent you can hold to account.** Tools, skills and workflows are data
  files. Every step runs under an autonomy tier, a policy and an audit trail.
- **A GUI you describe in a few lines.** NXUI is a small layout language with
  26 app templates and 100 ready-made medical screens, 3D views, barcodes
  and live video panes.
- **Python built in.** MicroPython with device libraries for the GUI, camera,
  audio and voice, files, networking, and scikit-learn style models.
- **Networking and security in the kernel.** TLS 1.3 and SSH with
  post-quantum hybrid key exchange by default, SFTP, gRPC, a firewall,
  encrypted storage, signed updates with rollback, and a hash-chained audit
  log.
- **Medical protocol listeners.** FHIR, HL7 v2, DICOM and IEEE 11073 over
  mutual TLS, for building and testing integrations. The device receives,
  finds and returns DICOM images, and can look up patients and results on a
  hospital's FHIR and HL7 servers, read-only, also by asking the on-device
  agent once an Admin allows it. FHIR reads can require a token
  from the hospital's own SMART server. Experimental and off by default: a
  clinician can send device readings to an EHR over FHIR or HL7 v2.
- **Devices you can manage.** Signed settings choose the app a device opens,
  lock its console or restart it. A device can fetch them from your own
  certificate service and report back, and your app starts again after a crash.
- **Ways to extend it.** Python apps, sandboxed Rust apps (Wasm), signed
  loadable drivers in C or Rust, workflow files, and a
  [VS Code extension](https://marketplace.visualstudio.com/items?itemName=nexusai.nexusai-os-dev)
  that scaffolds and deploys them.

Each item, with how far it has been tested, is in the
[reference](docs/REFERENCE.md#current-scope).

## Watch it run

The full recordings, each a short video:

- **On an Orange Pi 5B:** [A model answers on the board](docs/site/media/nexusai-ai-5b.mp4), [the agent plans and runs a task](docs/site/media/nexusai-agents-5b.mp4), [ask the model inside the editor](docs/site/media/nexusai-editor-ai-5b.mp4), [the GUI on a 4K display](docs/site/media/nexusai-gui-4k.mp4).
- **In QEMU:** [Apps from one sentence](docs/site/media/nexusai-templates-qemu.mp4), [3D views](docs/site/media/nexusai-organ3d-qemu.mp4), [monitoring screen, simulated data](docs/site/media/nexusai-icu-qemu.mp4), [Python on the device](docs/site/media/nexusai-python-qemu.mp4), [agent workflows](docs/site/media/nexusai-workflows-qemu.mp4), [the console](docs/site/media/nexusai-console-qemu.mp4), [FHIR over mutual TLS](docs/site/media/nexusai-fhir-qemu.mp4), [DICOM store and query](docs/site/media/nexusai-dicom-qemu.mp4).

Patient data shown is simulated or synthetic.

## Put it on a board

The Orange Pi 5B (RK3588S) and the Orange Pi 5 Plus (RK3588) are the boards
it runs on today.

```bash
make flash BOARD=orangepi-5b DEV=1
make flash BOARD=orangepi-5-plus DEV=1   # dual boot from the SD card, same models as the 5B
```

This builds the image, finds your SD card, asks before it writes and verifies
the write. Add `MODELS=0` for a small kernel-only image, and `DEVICE_SEED=1` so each
card makes its own file-system key at first boot instead of sharing the one
baked into the image (`make flash-config DEVICE_SEED=1` keeps it; `fs key`
on the console shows it). Details are in the
[flashing runbook](docs/deployment/FLASHING.md) and the
[5B board guide](docs/ORANGEPI_5B_BOARD.md).

| Platform | State |
| --- | --- |
| QEMU `virt` | Reference platform; most tests run here |
| Orange Pi 5B | Boots and runs on hardware |
| Orange Pi 5 Plus | Boots on hardware from the SD card; language models, Wi-Fi, HDMI input, real-time video streaming and AI screening of the live frames work |
| Orange Pi 5 Ultra, AI Station | Board profiles, not yet run on hardware |
| Raspberry Pi, Arduino Ventuno Q, TI AM62x | Early scaffolds |

## Build something

| I want to | Start here |
| --- | --- |
| Write a Python or GUI app | [App development](docs/development/APP_DEVELOPMENT.md), [NXUI](docs/gui/nxui.md), [Python API](docs/python_api/README.md) |
| Write a Rust app | [Rust apps](docs/development/rust-apps.md) |
| Try a Rattle app (experimental) | [Rattle apps](docs/development/rattle-apps.md) |
| Add a driver | [Loadable drivers](docs/development/loadable-drivers.md) |
| Give the agent a workflow | [Workflows](docs/development/workflows.md), [Packages](docs/development/packages.md) |
| Connect a sensor | [Sensor developer framework](docs/development/sensor-developer-framework.md) |
| Talk to the medical listeners | [Medical listeners](docs/development/medical-listeners.md) |
| Read from a hospital's FHIR or HL7 server | [Reading from a hospital's servers](docs/development/medical-remote.md) |
| Send device readings to an EHR (experimental) | [Sending results](docs/development/medical-send.md) |
| Let an app or the agent use patient records (experimental) | [Medical access for apps](docs/development/app-medical-access.md) |
| Keep an app running | [app.profile](docs/development/app-profile.md) |
| Manage many devices | [Device management](docs/development/mdm.md) |
| Operate a device | [Handbook](HANDBOOK.md) |
| Work on the kernel | [AGENTS.md](AGENTS.md), [Architecture](docs/architecture/system-overview.md) |

## Open source and evolving

NexusAI OS is open source and moves quickly. It runs today on the Orange Pi
5B: it boots, drives the display and the GUI, runs the language models on the
NPU, plans with the agent, and serves SSH over Ethernet. New features land in
QEMU first and move to the board from there; the
[reference](docs/REFERENCE.md#current-scope) tracks each one.

Use it, build on it, or make a product from it: vendors and users decide what
they use it for, and are responsible for that use. [ROADMAP.md](ROADMAP.md)
shows where it is heading, and
[docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md) lists the state
of the release work. Both are good places to find something to work on.

## Join in

Bug reports, board bring-up, drivers, apps and documentation are all welcome.
Read [CONTRIBUTING.md](CONTRIBUTING.md) to get set up, and
[SECURITY.md](SECURITY.md) to report a vulnerability. To support the project,
see [GitHub Sponsors](https://github.com/sponsors/oeminaga).

## Contributors

- **Okyaz Eminaga** — author and maintainer
- **AI coders** — much of the code was written with AI coding assistants under
  the maintainer's direction and review: Claude (Anthropic) and Kimi (Moonshot AI)

## License

NexusAI OS is free software under the **GNU General Public License v2.0 only**
(`GPL-2.0-only`), Copyright (C) AI VOBIS LLC and Okyaz Eminaga. See [LICENSE](LICENSE) and
[NOTICE](NOTICE). Bundled assets and vendored code keep their own terms, listed
in [THIRD_PARTY.md](THIRD_PARTY.md).

If you build a product or a derived system on NexusAI OS, please say so
("Based on NexusAI OS", with a link to this repository) in its documentation
or its about screen, and cite it in published work
([CITATION.cff](CITATION.cff)). This is a request, not a license condition;
see [NOTICE](NOTICE).

The software is provided without warranty (GPL-2.0, sections 11 and 12).
Integrators are responsible for the safety and regulatory status of products
built on it.
