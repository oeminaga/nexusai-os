# Roadmap

NexusAI OS is pre-production. The authoritative list of what stands between the
project and a production release is
[docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md); this file is the
readable summary of direction and does not repeat its details, which change.
The same plan is shown on the site's Roadmap page.

## Now: close the release blockers

- External audit of the custom TLS and crypto implementation.
- Board evidence (Orange Pi 5B) for the watchdog, fault response, trusted time, soak and recovery.
- An OTA rehearsal on a board (stage, confirm, roll back), an authenticated download, and a first-stage fallback when a slot fails to load.
- Production provisioning inputs (device certificates, persistent SSH host key, provisioned filesystem key).
- Hardware-rooted trust story per target: secure boot, key storage, rollback protection, and IOMMU isolation (NPU implemented, other devices next).
- A scan for code copied from other projects, and removal or replacement of anything that conflicts with the license.
- A documented, signed release process, and published ready-to-write images with checksums for each board.
- Board verification of features that are QEMU-verified today (DHCP routing, trusted time, hardware randomness, the service pump).

## Next: breadth and depth

- **Networking:** IPv6; Wi-Fi, cellular and Bluetooth data paths; a board run of outbound TLS certificate-chain verification; egress controls.
- **Storage integrity:** an integrity tag on file data, a filesystem checker, stronger audit-log durability.
- **Medical protocols:** broader coverage validated against external interoperability suites (such as HL7 forwarding to other systems, DICOM retrieval with C-MOVE and C-GET, worklist procedure-step updates, and 11073 over USB and Bluetooth); the medical bundle in board images.
- **Agent governance:** board verification of signed agent packages, policies and one-use approvals; a deny command for staged actions.
- **Zero trust:** board verification of the client access policy that comes from the signed certificate bundle; the same policy for SSH keys.
- **Speech:** board verification of speech-to-text, text-to-speech and microphone capture on the Orange Pi 5B.
- **Loadable drivers:** board verification of signed driver packages and plug and play, and more bus types beyond I²C.
- **Recording export:** board verification of the USB-C device transport (the read-only USB drive and MTP).
- **Hardware:** more boards verified on silicon; NPU coverage and speed; runtime device-tree discovery and power management for the NPU; a thermal governor.
- **NXGraph:** load custom models at runtime without rebuilding the kernel, batched (more than one sample) inference, chunked NPU dispatch for very large layers, grouped and dilated convolution, and wider ONNX operator coverage.
- **AI:** faster first token for the console LLM; quality work on the small on-device models.

## Later

- Board verification of EL0 timer pre-emption; interrupt-driven built-in drivers and broader isolation between kernel components.
- Memory hardening (write-xor-execute, PAN, BTI, pointer authentication) and stack guards.
- Break-glass access, kiosk mode, USB device allowlist, certificate-expiry monitoring, enterprise identity (LDAP, OIDC, SAML), time zones, an alarm bus, support bundles and crash dumps, a remote attestation verifier, on-screen keyboard, SNMP and PTP.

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
