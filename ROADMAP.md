# Roadmap

The authoritative list of what stands between the
project and a release for deployment is
[docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md); this file is the
readable summary of direction and does not repeat its details, which change.
The same plan is shown on the site's Roadmap page.

## Now: close the release blockers

- External audit of the project's own TLS and cryptography.
- A green public CI run on every commit, and a documented, signed release process.
- Ready-to-write images with checksums for each board.
- Board evidence on the Orange Pi 5B for the watchdog, fault reset, trusted time, soak and recovery.
- An OTA rehearsal on a board: stage, confirm, roll back, authenticated download, and a fallback when a slot fails to load.
- Production provisioning: device certificates, a persistent SSH host key and a provisioned filesystem key.
- Hardware trust per board: secure boot, key storage, rollback protection, and IOMMU isolation beyond the NPU.
- A scan for code copied from other projects, with anything that conflicts with the license removed or replaced.

## Next: breadth and depth

- **Board verification:** much of the newest work has run only on a host or in QEMU. Each of these needs its board run: speech-to-text, text-to-speech and the microphone; signed loadable drivers and plug and play; the read-only USB drive and MTP export; signed agent packages and approvals; the client access policy from the signed certificate bundle; real-time detection and the live video pane; the redundancy group; device management with its check-in and lock; app recovery; Python `asyncio` during a model answer.
- **Networking:** IPv6; board verification of Bluetooth and enterprise Wi-Fi on the Orange Pi 5 Plus; a cellular data path; egress controls.
- **Storage:** an integrity tag on file data, a board run of the filesystem checker, stronger audit-log durability.
- **Medical protocols:** runs against external interoperability suites and real peer devices; DICOM C-MOVE; a board run of the hospital look-ups and the agent's session, and a run against a hospital's test server; 11073 over USB and Bluetooth.
- **Device management:** one upload for many devices in the certificate service, and erasing a device remotely.
- **Hardware:** on the Orange Pi 5 Plus, board runs of both Ethernet ports, the second HDMI output and the display planes; more boards verified on silicon; NPU coverage and speed; runtime device-tree discovery; NPU power management; a thermal governor.
- **AI:** faster reading of long prompts, a faster first token at the console, and better answers from the small on-device models. NXGraph: models loaded at runtime, batched inference and wider ONNX operator coverage.

## Later

- Board verification of timer pre-emption for user-level tasks; interrupt-driven built-in drivers; stronger isolation between kernel components.
- Memory hardening: write-xor-execute, PAN, BTI, pointer authentication and stack guards.
- Operations: break-glass access, kiosk mode, a USB device allowlist, certificate-expiry monitoring, enterprise identity (LDAP, OIDC, SAML), time zones, support bundles and crash dumps, a remote attestation verifier, an on-screen keyboard.

## Request a feature

Anyone can propose a feature. Search the open feature requests (issues labelled
`enhancement`) first; if it is new, open a *Feature request* issue (it asks for
the problem, area, target board and whether you can build it), or start a thread
in Discussions → Ideas. Larger features are agreed in the issue before code is
written; see [CONTRIBUTING.md](CONTRIBUTING.md). Security problems are not
feature requests: use the private advisory process in [SECURITY.md](SECURITY.md).

## Always

- Honest status: what is board-verified vs QEMU-verified is stated, never implied.
- Contributions welcome — see [CONTRIBUTING.md](CONTRIBUTING.md).
