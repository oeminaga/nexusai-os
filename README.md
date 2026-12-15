# NexusAI OS

[![CI](https://github.com/oeminaga/nexusai-os/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/oeminaga/nexusai-os/actions/workflows/ci.yml)
[![License: GPL-2.0-only](https://img.shields.io/badge/license-GPL--2.0--only-blue.svg)](LICENSE)

**An operating system for AI devices, written from scratch in Rust.** It boots
straight on the board with no Linux underneath, runs language models on the
device, and brings its own console, GUI, Python, networking and security in
one binary.

![A language model answering, an agent running a plan and the editor's Ask AI, all on the board](docs/site/media/readme-ai-board.gif)

*Recorded on an Orange Pi 5B with no cloud call: the model answers a
question at 19 tokens per second, the agent turns a sentence into a plan and
runs it, and the editor's Ask AI writes a function you accept and run.*

| | | |
| :---: | :---: | :---: |
| ![Apps opened from one sentence](docs/site/media/readme-gui.gif) | ![A monitoring screen with simulated data](docs/site/media/readme-monitor.gif) | ![A 3D view turning in a window](docs/site/media/readme-3d.gif) |
| An app from one typed sentence | A monitoring screen, simulated data | A 3D view (a generated illustration) |

More recordings are [further down](#watch-it-run).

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
  tasks and a coder model writes scripts and GUIs. A remote endpoint is
  optional, never required.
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
  mutual TLS, for building and testing integrations.
- **Ways to extend it.** Python apps, sandboxed Rust apps (Wasm), signed
  loadable drivers in C or Rust, workflow files, and a VS Code extension that
  scaffolds and deploys them.

Each item, with how far it has been tested, is in the
[reference](docs/REFERENCE.md#current-scope).

## Watch it run

Click a picture to play the recording. The first four were recorded on an
Orange Pi 5B, the rest in QEMU. Patient data shown is simulated or synthetic.

| | | |
| :---: | :---: | :---: |
| [![A model answers on the board](docs/site/media/ai-poster.jpg)](docs/site/media/nexusai-ai-5b.mp4)<br>A model answers on the board | [![The agent plans and runs a task](docs/site/media/agents-poster.jpg)](docs/site/media/nexusai-agents-5b.mp4)<br>The agent plans and runs a task | [![Ask the model inside the editor](docs/site/media/editor-ai-poster.jpg)](docs/site/media/nexusai-editor-ai-5b.mp4)<br>Ask the model inside the editor |
| [![The GUI on a 4K display](docs/site/media/gui-poster.jpg)](docs/site/media/nexusai-gui-4k.mp4)<br>The GUI on a 4K display | [![Apps from one sentence](docs/site/media/nexusai-templates-poster.jpg)](docs/site/media/nexusai-templates-qemu.mp4)<br>Apps from one sentence | [![3D views](docs/site/media/nexusai-organ3d-poster.jpg)](docs/site/media/nexusai-organ3d-qemu.mp4)<br>3D views |
| [![Monitoring screen, simulated data](docs/site/media/nexusai-icu-poster.jpg)](docs/site/media/nexusai-icu-qemu.mp4)<br>Monitoring screen, simulated data | [![Python on the device](docs/site/media/python-poster.jpg)](docs/site/media/nexusai-python-qemu.mp4)<br>Python on the device | [![Agent workflows](docs/site/media/workflows-poster.jpg)](docs/site/media/nexusai-workflows-qemu.mp4)<br>Agent workflows |
| [![The console](docs/site/media/console-poster.jpg)](docs/site/media/nexusai-console-qemu.mp4)<br>The console | [![FHIR over mutual TLS](docs/site/media/nexusai-fhir-qemu-poster.jpg)](docs/site/media/nexusai-fhir-qemu.mp4)<br>FHIR over mutual TLS | [![DICOM store and query](docs/site/media/nexusai-dicom-qemu-poster.jpg)](docs/site/media/nexusai-dicom-qemu.mp4)<br>DICOM store and query |

## Put it on a board

The Orange Pi 5B (RK3588S) is the board it runs on today.

```bash
make flash BOARD=orangepi-5b DEV=1
```

This builds the image, finds your SD card, asks before it writes and verifies
the write. Add `MODELS=0` for a small kernel-only image. Details are in the
[flashing runbook](docs/deployment/FLASHING.md) and the
[5B board guide](docs/ORANGEPI_5B_BOARD.md).

| Platform | State |
| --- | --- |
| QEMU `virt` | Reference platform; most tests run here |
| Orange Pi 5B | Boots and runs on hardware |
| Orange Pi 5 Plus, 5 Ultra, AI Station | Board profiles, not yet run on hardware |
| Raspberry Pi, Arduino Ventuno Q, TI AM62x | Early scaffolds |

## Build something

| I want to | Start here |
| --- | --- |
| Write a Python or GUI app | [App development](docs/development/APP_DEVELOPMENT.md), [NXUI](docs/gui/nxui.md), [Python API](docs/python_api/README.md) |
| Write a Rust app | [Rust apps](docs/development/rust-apps.md) |
| Add a driver | [Loadable drivers](docs/development/loadable-drivers.md) |
| Give the agent a workflow | [Workflows](docs/development/workflows.md), [Packages](docs/development/packages.md) |
| Connect a sensor | [Sensor developer framework](docs/development/sensor-developer-framework.md) |
| Talk to the medical listeners | [Medical listeners](docs/development/medical-listeners.md) |
| Operate a device | [Handbook](HANDBOOK.md) |
| Work on the kernel | [AGENTS.md](AGENTS.md), [Architecture](docs/architecture/system-overview.md) |

## Where it stands

NexusAI OS runs today on the Orange Pi 5B: it boots, drives the display and
the GUI, runs the language models on the NPU, plans with the agent, and
serves SSH over Ethernet. New features are built and tested in QEMU first;
the [reference](docs/REFERENCE.md#current-scope) says for each one whether it
has also run on the board.

It is under active development and not ready for production or clinical use,
and it holds no certification. The medical screens and listeners are for
development and integration work; their data is simulated and their alarm
limits are design values without clinical sign-off. What a release still
needs is in [docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md), and
the direction is in [ROADMAP.md](ROADMAP.md).

## Join in

Bug reports, board bring-up, drivers, apps and documentation are all welcome.
Read [CONTRIBUTING.md](CONTRIBUTING.md) to get set up, and
[SECURITY.md](SECURITY.md) to report a vulnerability. To support the project,
see [GitHub Sponsors](https://github.com/sponsors/oeminaga).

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
