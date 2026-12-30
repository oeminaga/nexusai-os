# Changelog

All notable changes to NexusAI OS. The version is `Cargo.toml`'s `version`;
build.rs stamps it into the firmware version printed at boot, served over
gRPC and used in OTA metadata. Format: Keep a Changelog 1.1.0
(https://keepachangelog.com/en/1.1.0/). IEC 62304 §8.3 configuration-status
accounting: every release tag has a section here.

## [0.7.0] — Unreleased

Everything after `v0.6.1-api-docs` (1,430 commits as of 2026-10-01, and several hundred more since; see
`git log v0.6.1-api-docs..HEAD`). Highlights: Orange Pi 5B bring-up (EL3
skeleton → TF-A BL31 → kernel, DWMMC microSD at SDR104, GMAC Ethernet,
HDMI-TX via VOP2, UVC capture, RKNPU INT8 LLM decode); EFS2 filesystem;
medical listeners (FHIR / MLLP / DICOM / 11073 over mTLS); OTA doorbell
(virtio); the 2026-09-29 compliance and documentation truth pass.
Release gate open — see docs/PRODUCTION_READINESS.md.

### Upgrade note — EFS2 on-disk format v6 (2026-11-26)
- A v6 kernel migrates a format-v5 volume in place on its first CONFIRMED
  boot; on an OTA probation boot the volume stays v5 (and writable) so a
  rollback finds a volume the previous kernel can mount.
- Kernels older than c5acdf3f FORMAT a volume they cannot read.  Before the
  first v6 release reaches an A/B device, BOTH slots must run a release at
  or after c5acdf3f (or the v6 release must be confirmed in both slots), or
  a later fallback to the old slot destroys the migrated volume.  See
  docs/deployment/AB_PARTITION_LAYOUT.md and docs/architecture/efs2-format-v6.md.

### Security — console lines with a password or key (2026-12-22)
- `llm remote claude|anthropic|gemini|google|compatible|openai-compatible
  <key>` and `nexusos-agent remote key <key>` were saved in the persisted
  command history. They no longer are. Replace a key entered that way on an
  older image and clear its history.
- A line with a credential typed while a guided flow was waiting, or with a
  mistyped command name, could be sent to the chat model, including a remote
  one. It now runs as a command or is refused. A question that quotes `--by`
  followed by more words is refused too.

### Added — access tokens from a hospital's SMART server (2026-12-23)
- The FHIR patient routes can require an access token from the hospital's
  SMART authorization server besides the client certificate. Off until an
  Admin loads a signed settings file (`medstream smart load`) and runs
  `medstream enable smart`; `smart-only` closes certificate-only access.
  Guide: docs/development/medical-listeners.md.
- On a boot whose volume did not mount, remote patient reads now answer 503
  until the volume mounts or an Admin runs `medstream smart remove`, also on
  a device that never used SMART.
- **Upgrade note.** `/etc/agentic/medical/medstream.conf` gains the lines
  `smart=` and `smart_only=` the next time a `medstream` switch is changed.
  An older release refuses that file and starts with every `medstream`
  switch off: after a rollback, switch the listeners you need on again.

### Added — medical protocols and models (2026-12-22 and 2026-12-23)
Host and QEMU evidence only; nothing here ran on a board.
- FHIR: the kept patient data is checked with the HL7 validator (US Core
  6.1.0) and nine Inferno groups; Provenance, Practitioner, Organization,
  Location and Specimen are served. `fhir.open()` tells an app on the device
  which kept resources changed, `fhir.kept()` reads them.
- DICOM: storage of 34 image classes, JPEG-LS and JPEG 2000 objects kept
  without a decoder, C-GET behind its own switch (`medstream enable
  dicom-get`), no limit on C-FIND matches, and exam reports (MPPS) shown next
  to the HL7 order.
- HL7: the census and orders hold 256 entries each and results 1024; a type
  that is not processed is answered AA "Message type not processed".
- Reading from a hospital's FHIR and HL7 servers, read-only (`medical
  remote`). Guide: docs/development/medical-remote.md.
- Ternary (-1/0/+1) models, BitNet b1.58 2B4T first; CPU only, model slot 6 of
  the Orange Pi 5 Plus full image. See docs/architecture/llm-runtime.md.

### Added — signed Bluetooth policy (2026-12-29)
Host and QEMU evidence with a simulated sensor; no board has a working radio yet.
- A management profile can list a site's Bluetooth sensors and set a level
  (`high`, `standard`, `basic`). Staff pair a listed sensor without an Admin; at
  `high` nothing else can be used. A device without such a profile works as
  before. Guide: docs/development/mdm.md, section Bluetooth.
- Upgrade order: certificate service first (an older one refuses the new report
  line), then the devices (an older image refuses the whole profile), then the
  profiles. A device rolled back to an older image does not enforce the policy.
- A Bluetooth link that loses its encryption, also by a failed repeated pairing,
  no longer counts as paired.

### Added and changed — 2026-12-24 to 2026-12-28
Summary, not a per-change record. Host and QEMU evidence unless a line says
otherwise.
- Device management (`nxmdm 2`): the profile can lock the local console and keep
  an app running, is signed with the site's own key, and can be fetched from the
  certificate service, where a second person approves it. Version 1 files are
  not accepted. Guide: docs/development/mdm.md.
- Apps: `app.profile` (restart after a crash or hang, saved state), `startup
  keep`, signed Python apps with rights of their own.
- Medical access for apps and the agent, approved by an Admin per right and
  server: `records.ask`, `results.send`, and raw look-ups of one patient at a
  time, never a list. Guide: docs/development/app-medical-access.md. HL7
  messages for an app may be 4 MiB (1 MiB before).
- Models: Qwen3-4B shares every layer between NPU and CPU (Orange Pi 5 Plus,
  2026-12-28: 6.79 tok/s, one run); BitNet 2B ran on the same board (2026-12-27:
  15.7 tok/s), and its kernel was made faster after that run.
- Editor: Ask AI uses the coder model for `.py` files when one is loaded.
- Agent: the world model checks a plan against the device's state.
- Boot: the prompt appears before the slow optional work.
- Web search: errors have names, results are readable, an answer may be 1 MiB;
  `tools/searxng` starts a search server in Docker.
- Wi-Fi on the 5 Plus joins 5 GHz at 20 MHz by default (one board join with
  DHCP and ping, 2026-12-28).

### Security — 2026-12-24 to 2026-12-26
- SSH password guessing blocks the guessing address for 15 minutes; many
  addresses together close SSH except for `fw ssh-allow`. Before, three wrong
  logins closed every port, across restarts. The agent no longer switches the
  firewall on.
- Only the system writes, renames or removes the audit files, and a busy script
  no longer loses audit rows.
- A closed folder (`fs acl ... deny`) also hides its file names, cannot be
  renamed around its rule, and its recordings are not exported over USB.
- The event log keeps only the command word of a line typed over SSH. Change any
  password that was typed that way on an older image.

### Added — `fs salvage` (2026-11-27)
- A degraded boot whose EFS2 mount failed at `log-replay` (a lost record in
  the middle of the log) or `migration` can read the committed prefix back
  read-only at the local console: `fs salvage status`, `fs salvage mount
  CONFIRM`, `fs salvage ls|cat|copy`, `fs salvage off`.  The view is a
  separate instance no other reader or kernel config load sees; nothing is
  written to the device, storage stays OFF, each verb is audited, a reboot
  starts degraded again.  Records after the hole are not merged.  Only
  inline files (<= 3993 bytes) are recoverable: recordings and other
  extent-backed files read as errors (no integrity tag; per-extent AEAD is
  open).  Fix round 1: salvaged names and bytes never reach the console log
  or history, `/etc`, `/ota`, `/var/lib`, `/var/log` are never read out, an
  unreadable slot ends the prefix, copies are `.SALVAGED` and never
  overwrite.  No host dump tool.  Host and QEMU evidence only, not
  board-verified.

### Added — 2026-11-28 to 2026-12-13 (summary; see `git log` and AGENTS.md)
This section is a summary written on 2026-12-13, not a per-change record.
Unless a line says otherwise the evidence is host tests and QEMU, not a board.
- Security: post-quantum signatures required by default (ML-DSA-65 for TLS,
  SSH, OTA, signed configuration); outbound TLS chain validation with CA
  anchors and an operator revocation list; zero-trust client policy from the
  signed certificate bundle.
- Agent: workflow files (`nxworkflow/1`), packages (`nxpackage/1`) with
  tighten-only policies and one-use approvals, held questions, signed
  management profiles (`nxmdm 1`), startup app.
- Logging: interaction log with backup region and collector; redundancy
  group (default-off).
- Speech: speech-to-text (`listen`), spoken conversation (`listen talk`), the
  `voice` Python module; microphone capture on the 5B is unverified.
- Drivers and processes: signed loadable EL0 and native EL1 drivers with plug
  and play; EL0 RTOS services and static-ELF launch.
- GUI and vision: font library, NXUI `view3d`, screen and console capture,
  screensaver on the idle screen, real-time detection with the live pane,
  frame operations for device Python, sensor sources (NXSS).
- Medical listeners: typed HL7 census/orders/results, DICOM Part 10 storage
  with C-FIND, decoded 11073 measurements, FHIR device profile, `$validate`
  and gated patient-data reads; Python channels (`medstream`). 2026-12-13,
  host tests only: FHIR paging/sort/`_include`, further HL7 events, DICOM
  lossless JPEG and RLE, 11073 extended configurations, a DICOM Modality
  Worklist answered from kept HL7 orders (behind `medstream enable fhir`).
- Apps: Wasm and Python example apps embedded in the 5B images.

## [0.6.1] — 2026-05-07
- Human-readable and machine-readable management API docs (tag `v0.6.1-api-docs`).

## [0.6.0] — 2026-05-07
- REST + GraphQL management surface (tag `v0.6.0-mgmt-api`).

## [0.5.0] — 2026-05-07
- Board deployment (tag `v0.5.0-board-deployment`).

## [0.4.0] — 2026-05-07
- Hardware-target scaffolding (tag `v0.4.0-hardware-targets`).

## [0.3.0] — 2026-05-07
- Integration and hardening (tag `v0.3.0-integration-hardening`).

## [0.2.0] — 2026-05-07
- SP-2/3/4 readiness milestone (tag `v0.2.0-sp234-readiness`).

## [0.1.0] — 2026-05-06
- SP-0 foundational SDLC controls (tag `v0.1.0-sp0-foundation`).
