# NexusAI OS Production Readiness

**Date:** 2026-04-24 (first issued; sections carry their own dates, last reviewed against the tree 2026-12-13)
**Status:** Blocked
**Scope:** Current repository state for QEMU virt and adjacent device targets

This document is the release-gate source of truth for NexusAI OS. It supersedes optimistic wording elsewhere in the repo when those documents conflict.

## Current State

This document tracks the project's own release gate: what is done, what is
tested, and what is still open. Vendors and users decide what they use the
system for, and are responsible for that use; the facts below are here to help
them decide.

The main open items are:

- [README.md](../README.md) points to this gate for the release state and tags most features as QEMU-only, unverified or scaffold; one board (Orange Pi 5B) boots on silicon.
- [docs/security/THREAT_MODEL_REFRESH.md](security/THREAT_MODEL_REFRESH.md) marks the custom TLS implementation as `HIGH RISK` and `BLOCKS PRODUCTION` pending an external audit.
- [SECURITY.md](../SECURITY.md) still lists material deployment limitations including custom TLS without external audit, outbound TLS server authentication that is per-host and opt-in (leaf pin or chain validation to an operator trust anchor; no CA bundle, no CRL/OCSP - only an operator deny list of certificate fingerprints since 2026-12-12; host- and QEMU-tested, no board run), an IOMMU that covers the NPU only (not board-verified), monolithic-kernel trust assumptions (a deliberate, accepted decision — see [RFC 0001](rfcs/0001-el0-process-dispatch.md)), and trusted physical UART access.
- [branding.yaml](../branding.yaml) is not production-provisioned yet: TLS certificate/key paths and the SSH host key path are empty, and filesystem encryption still defaults to ephemeral per-boot keys instead of a provisioned persistent root secret.

## What Is Already Strong

- OTA update flow includes signed-artifact verification, rollback guard, and replay-resistant persisted state.
- SSH defaults to key-based access with brute-force throttling and bounded session counts.
- Filesystem encryption and provisioned key-seed workflows exist for persistent encrypted images.
- The agent workflow and LLM remediation regressions currently pass through the existing expect harnesses.
- A repeatable readiness gate now exists through `make verify-production-readiness`, with non-gating visibility available through `make test-production-readiness`.
- The Rust `getrandom` hook now routes through the kernel ChaCha20 CSPRNG rather than the legacy compatibility PRNG.
- The kernel currently compiles for the main agentic QEMU feature set with:

```bash
cargo check -q --target aarch64-unknown-none --features agentic-os,display-virtio-gpu
```

## Medical Protocol Runtime Surface

The `medical-device` feature bundle now gates real listener code
(`mllp`, `dicom`, `ieee-11073`, `fhir-r4`), all TLS 1.3 with mandatory
mTLS. The runtime surface per protocol is intentionally narrow and
must not be overclaimed:

- **FHIR R4 (HTTPS, port 8443):** read-only server surface —
  `/fhir/metadata`, `/fhir/DeviceDefinition` (also by id),
  `/fhir/StructureDefinition/nexusai-device-definition`,
  `/fhir/DeviceDefinition/$validate`, `/fhir/$graphql`. The served
  DeviceDefinition declares the project's own profile (status `draft`,
  no implementation guide behind it, never run through an external
  validator) and `$validate` checks a posted DeviceDefinition against
  that one profile; it stores nothing. Since 2026-12-12 the server also
  reads the kept patient data: Patient, Encounter, ServiceRequest and
  Observation (read, and search with a fixed parameter list; an unknown
  parameter is refused), each with its own `$validate`. These reads need
  the patient-read scope on the client certificate AND the operator
  switch `medstream enable fhir` (off by default). Since
  2026-12-22 the served resources are checked on the host with the HL7
  validator (US Core 6.1.0, 0 errors) and with nine groups of the Inferno
  US Core Test Kit (57 required tests pass, 4 fail or are skipped, each
  listed with its reason in `tools/fhir_check/inferno_known.json`), on
  synthetic data over plain HTTP. Provenance, Practitioner,
  Organization, Location and Specimen are served too. The
  CapabilityStatement names the US Core server statement (owner decision,
  2026-12-22): a self-declaration, not a certification, made although the
  device does not provide SMART App Launch by itself and a few elements have
  no HL7 v2 source. Since 2026-12-23 the patient reads can also require an
  access token from the hospital's SMART authorization server, checked on
  every request together with the client certificate; off until an Admin
  loads a signed settings file. Run in QEMU and, on the host, with tokens of
  a Keycloak server; never with a hospital's server. An app on the device can
  receive change notices (`fhir.open()`: type and id, no values); remote
  clients get none. QEMU and host tested, board-untested. No
  write/update/delete routing, no terminology checks.
- **HL7 v2 over MLLP/TLS (port 2575):** MSH is parsed with the declared
  delimiters and AA/AE/AR ACKs are returned. With no script attached,
  ADT A01-A04, A06-A08 and A11-A13 update an in-RAM census (256 places)
  and ORM^O01, OML^O21, OMG^O19, OMI^O23 and ORU^R01/R30/R31/R32 go into
  in-RAM rings (256 orders, 1024 results); any other type is answered AA
  "Message type not processed" and counted; a repeated control id is acknowledged and kept once. Nothing
  is persisted, nothing reaches the vitals bus or an alarm, and nothing
  is forwarded: received messages are not relayed, and the only outbound HL7
  messages are the patient query and the result message below. The console views
  (`medical hl7 census|orders|results|clear`, sign-in required) ran in
  QEMU once, in the site recording (`make record-medical-listeners`,
  2026-12-12, lab-no-mfa build): one ADT^A01, one ORM^O01, a repeated
  ORU^R01, the AE for an ORU without OBR, the three read views and
  `clear`. Every processed type, AE, AR and full lists run in QEMU in
  `make test-medical-e2e` since 2026-12-23; board-untested.
  Device Python reads the same parser and, behind the `medstream` switch,
  the kept records (`hl7.parse`, `hl7.census|orders|results`).
  The duplicate check is per client certificate.
- **DICOM TLS SCP (port 11112):** Verification (C-ECHO), storage of 81
  classes (C-STORE: images, reports, waveforms, radiotherapy; Secondary
  Capture alone before 2026-12-23),
  Study Root C-FIND and, since 2026-12-23, C-GET. Everything but storage is
  Implicit VR LE only; storage also takes Explicit VR LE, JPEG Baseline,
  lossless JPEG (Process 14 and its first-order form), RLE Lossless and,
  kept without a decoder, JPEG-LS and JPEG 2000. All of these were stored,
  found and fetched back byte for byte in QEMU with pynetdicom
  (`make test-dicom-toolkit`). Decoding for device Python is weaker
  evidence: the lossless decoders are host-tested against GDCM-written
  files, JPEG Baseline with a stand-in decoder
  (`docs/development/medical-listeners.md`).
  Objects are stored to EFS2 (`/rec/dicom/`) as Part 10 files and are
  never overwritten. C-FIND walks the stored files (no index; at most
  4096 objects searched). A Modality Worklist C-FIND is answered from the
  HL7 orders the MLLP listener keeps. The worklist and C-GET need the
  patient-read scope and an operator switch each, off by default. Nothing
  here was run against a modality, a PACS or a conformance tool. No
  C-MOVE, no storage commitment. Exam reports (MPPS) are taken and shown
  next to the order, in memory only, with no effect on the order; a completed exam
  leaves the worklist only under `medstream enable hide-done-exams`, off by
  default; tested with pynetdicom in QEMU. Objects stored
  before 2026-12-12 are raw data sets and are neither findable nor
  decodable. The Part 10 header of a stored file is host-tested only
  (the QEMU client cannot read device files).
- **ISO/IEEE 11073-20601 manager (TLS/TCP port 11073, NexusAI
  binding):** association (AARQ/AARE), configuration reports answered
  (standard configurations accepted, others unsupported-config, none
  stored), event-report receipt with PHI-safe audit metadata, and
  release (RLRQ/RLRE). Decoded observations are kept in RAM only (8
  agents x 32, 24 h) and read with `medical ieee11073 measurements`
  (sign-in required; run once in QEMU, in the site recording of
  2026-12-12, for one compact report). The APDU framing and
  nomenclature codes were corrected on 2026-12-12 against an
  open-source 20601 implementation's headers, not the standard text;
  some codes remain unverified and are marked in the source. No real
  agent has ever connected. TLS over TCP is not a standard 11073
  transport; no Bluetooth HDP exists, and USB PHDC is a host-tested
  recognition and framing leaf with no data path.
- **Sending results to an EHR (outbound, experimental):** `medical send`,
  feature `medical-send`, in no bundle and no board image, off at first boot.
  A Clinician at the local console releases recent IEEE 11073 readings for
  one patient, as a FHIR R4 transaction of Observations (SMART Backend
  Services sign-in) or as HL7 v2.5.1 `ORU^R01` over MLLP. A signed app or the
  agent sends only after an Admin approved it for the server; a Clinician
  confirms, except under the separate approval `send-unattended`, where nobody
  checks and the message says so (`docs/development/app-medical-access.md`,
  risk R-047 and hazard H-20 not accepted). Unconfirmed sends are
  held in RAM only and are lost at a restart. Never run against a real EHR or a real 11073
  device, not on a board; the guide says how far it is tested. Classical TLS
  1.3 is accepted for entered destinations, as for `medical remote`.
  Production mode needs a clinically reviewed code table and, for HL7, a
  patient query server (`lookup=`).
  Guide `docs/development/medical-send.md`.
- **Reading from a hospital's servers (outbound, since 2026-12-23):** a
  read-only FHIR R4 client with SMART Backend Services sign-in and an HL7 v2
  patient query (IHE PDQ) over mutual TLS. Off by default; an Admin enters
  each server with its certificate or CA fingerprint. Classical TLS 1.3
  certificates and key exchange are accepted on these connections only
  (`docs/compliance/CRYPTO_MODULE_STATEMENT.md`). Tested on the host and in
  QEMU against servers from this repository (`make test-medical-remote`);
  never against a hospital system, not on a board (test sheet
  `docs/evidence/board/2026-12-24-medical-remote-agent-g1.md`). The client certificate is
  self-signed, and with the default per-boot storage key the saved servers
  and keys are gone after a reboot. Guide `docs/development/medical-remote.md`.

These listeners inherit the same release blockers as the rest of the
network surface — above all the external TLS/crypto audit (Blocker 1).
Narrow protocol support is not a conformance claim: none of these
paths has been validated against an external interoperability test
suite (e.g. IHE connectathon tooling).

## NPU DMA isolation (IOMMU) - board verification pending

NPU DMA isolation behind the RK3588 IOMMU is code-complete (2026-11-01, UCF SBX-002); it is covered by host unit tests (page-table core, register sequences on a fake bank, audit value) and QEMU `make test-cli` only checks the `NoHardware` status line, so it has not been verified on silicon, so the "no IOMMU" limitation in `SECURITY.md` stands for every other DMA master (VOP2, rkvdec, xHCI, GMAC). Board checklist (Orange Pi 5B; the full procedure is `test_procedure` step 3 of SBX-002 in `docs/compliance/UCF_CONTROLS.yaml`):

- After one NPU job (e.g. `npu int8-selftest`), `iommu status` shows `mode=isolated` AND `live=yes` for every powered core used (mode alone only says what the next job-prepare will do), with `rearms=0`.
- `npu int8-selftest` passes with isolation live.
- A deliberate out-of-window NPU access raises one `IOMMU_FAULT` audit row, quarantines the NPU, and later NPU jobs fall back to the CPU.
- Read STATUS/DTE_ADDR on every IOMMU bank after a normal job: confirms whether the per-matvec NPU core reset leaves the banks alone (assumed, unverified); a state loss shows as a one-time `IOMMU state LOST` line + `rearms>0`.
- After a model unload (large unmaps), watch for IOMMU faults: emptied page-table pages are freed before `zap_lines`, and the IOTLB may cache DTE lines — zap before free if faults appear.
- Confirm the shared-SPI assumption (SPI 110-112 shared with the core job-done line), the DTE v2 round trip, the IOMMU bank state after the post-containment reset, and `switch_dte` on a bank whose master just faulted.

## Board online check-in (`cert sync`) - board verification pending

The trust-bundle check-in over pinned mTLS and the renewed-identity adoption (2026-11-26, UCF CR-009) are host-tested and QEMU-verified against the certsvc dev stack (`make test-cert-sync`, local only, needs Docker). No board has checked in against a real certsvc. Board gate G6 (`docs/evidence/board/2026-11-26-cert-sync-g6.md`) lists the steps: boot check-in, release-build stack peak, a check-in from a foreground GUI app, a live-content deferral, renewal adoption, a revoked and a deactivated board, offline fallback and reboot restore. Known limitations are in `docs/architecture/cert-sync.md`.

## Certificate service (certsvc) production gates - CI runner run pending

The certsvc production gates (2026-11-27, plan `docs/superpowers/plans/2026-11-27-certsvc-production-gates.md`, UCF `AC-006`, `CR-008`, `LOG-006`) are built and covered by host and Docker tests; certsvc is not deployed anywhere, and the CI job `certsvc` has not yet run on a GitHub runner.

Closed, with the evidence commands (run from `server/certsvc/` on 2026-11-27 unless noted):

- Serving login: the service serves as `certsvc_serve` (a `certsvc_app` member), only `certsvc migrate` uses the schema owner, and under prod an over-privileged login or a stale schema is a start-up refusal. `scripts/test.sh` (238 tests passed after the final-review fix wave, `test-certsvc: PASS serving_login=certsvc_serve shutdown=clean`) asserts the container's sessions are `certsvc_serve` and that prod refuses the owner login; `tests/privilege.rs`.
- OpenBao hardening (I8): AppRole with renewal, pinned CA file, root-policy refusal, `openbao-provision` split from a verify-only serving start, audited `issuer register`, the published least-privilege policy, nested `pki-tenant/<uuid>` sub-CA mounts. `scripts/test-hardened.sh` (`test-hardened: PASS ... negatives_403=13 audit_logins=9 audit_renewals=1`) against a non-dev OpenBao 2.4.0.
- User lifecycle (I6): invites, two-person account changes, inviter-relationship independence over every accepted invite (migration 0021) applied to the requester on approvals and to the target on every account-request decision, write-once invite rows, break-glass, the users portal and `certsvc user`. `tests/users.rs`, `tests/users_portal.rs`, `tests/schema.rs` in `scripts/test.sh`.
- System audit chain readers: operators read and verify it on `/portal/operators/audit` and download it from `/portal/operators/audit.csv`; the console runs `certsvc audit verify --system` and `certsvc audit export --system <out.csv>` (serving login). Tenant admins read only their own tenant's chain. `tests/users_portal.rs` in `scripts/test.sh`.
- Graceful shutdown: SIGTERM/SIGINT drain with a bounded grace; `tests/shutdown.rs` and the SIGTERM check in `scripts/test.sh` (`shutdown=clean`).
- Supply chain (I7): `scripts/supply-chain.sh` (`supply-chain: OK deny=350 crates audit=6 advisories ignored`, 2026-11-28 after the ring removal) runs cargo-deny and cargo-audit with one drift-checked ignore list; CI jobs `cargo-deny`, `cargo-audit` and `certsvc`, the nightly security job, and an SBOM line in `tools/compliance/generate_sbom.sh`.
- CI job `certsvc`: nxcert-bundle host tests, fmt + clippy correctness, the three scripts, images pinned by multi-arch index digest. `scripts/ci-local.sh` replays it in an arm64 Linux container on an Apple Silicon host (`ci-local: PASS all steps`, 2026-11-27); that is not a GitHub runner.

Remaining (block a production or pilot deployment):

- First run of the certsvc CI job on a GitHub runner (owner: restore GitHub Actions billing).
- Licences: owner decision 2026-11-28 — certsvc is hosted only (NexusAI runs it, never ships a binary or image; the GPL's conditions attach to distribution, not to running a server). The DEFAULT TLS provider is `aws-lc-rs` since 2026-12-25 (`ring` before; `aws-lc-sys` is partly Apache-2.0-only; acceptable only under that decision; one commented exception in `server/certsvc/deny.toml`, which also covers the dev-dependency `rcgen`). For when certsvc must be shipped, an opt-in ring-free build exists: `--no-default-features --features tls-rustcrypto` (Docker build arg `CERTSVC_CARGO_FLAGS`); `server/certsvc/scripts/ring-free-check.sh` (CI job `certsvc`, `ci-local.sh`) builds and compiles the tests of both variants and fails if ring or aws-lc is in the normal graph of the ring-free one. Both builds use our own clean-room `sync_wrapper` (`server/certsvc/third_party/sync_wrapper`). `webpki-roots` (CDLA-Permissive-2.0) is a permissive data licence with no GPL conflict.
- Ring-free build: since 2026-12-25 the whole service refuses to start while `CERTSVC_BOARD_TLS_*` is set, because the provider has no post-quantum algorithms and default devices accept nothing else; without those settings it serves the portal only. Risk: it runs on `rustls-rustcrypto` 0.1.0-pre.0, which states "USE THIS AT YOUR OWN RISK! DO NOT USE THIS IN PRODUCTION" and "Not only that this is incomplete that only few selected TLS suites implemented (it should be well enough to cover 70% of the usage), but the elephant in the room is that neither did rustls nor RustCrypto packages were formally verified and certified with FIPS compliance." Two confirmed deviations: no all-zero X25519 shared-secret check (RFC 8446 §7.4.2) and `confidentiality_limit: u64::MAX` on every AEAD suite (no forced key update, RFC 8446 §5.5). An RSA board-listener key would sign through the `rsa` crate (0.10.0) in that build. It also needs a vendored sqlx-core 0.8.6 (`server/certsvc/third_party/sqlx-core`, TLS provider selection only, `NexusAI patch:`), to be rebased by hand on every sqlx update. Evidence: host and Docker tests.
- `make test-cert-sync` on the default build (`aws-lc-rs`, ML-DSA-65 board listener): PASSED 2026-12-25 against a default device kernel, which accepts only post-quantum TLS (QEMU and Docker on one host, no board). Steps 10 and 11 (SSH refusal, USB certificate export) run on a second, migration kernel (`NEXUSAI_ALLOW_CLASSICAL=1`), because a default kernel refuses the classical SSH key and RSA recipients they use.
- `make test-cert-sync` on the opt-in ring-free build (`tls-rustcrypto`): PASSED 2026-11-28 at 7b87593c, 27 steps (QEMU and Docker on one host, no board; kernel built from committed code). It shows the kernel's own TLS 1.3 client interoperates with the board listener on that provider; it does not change the provider's pre-release status or its two deviations listed above. The then-default (ring) build PASSED the same test on 2026-11-28 at 911a92c8, 27 steps, after the provider plumbing moved into `src/tls.rs` (QEMU and Docker on one host, no board; kernel built from committed code).
- PostgreSQL TLS was tested against a fake SSLRequest/TLS server only (`server/certsvc/tests/db_tls.rs`); the Compose PostgreSQL runs without TLS. Pre-existing (upstream sqlx behaviour): the PostgreSQL client trusts the pinned `sslrootcert` PLUS the public webpki-roots set, so `verify-full` also accepts a publicly issued server certificate.
- Six advisory ignores with a written reason (RUSTSEC-2026-0374, RUSTSEC-2026-0387, RUSTSEC-2023-0071 rsa 0.9 Marvin, RUSTSEC-2025-0134, RUSTSEC-2026-0459, RUSTSEC-2024-0436 paste unmaintained, a build-time proc-macro of rustls-rustcrypto, optional `tls-rustcrypto` feature only); follow-up: the rsa 0.10 / p256 0.14 migration of the CSR checks.
- HIPAA business-associate determination `PRIV-003` (owner).
- OpenBao seal / KMS auto-unseal, HA and backups: operations runbook, `KEY-002`. The serving token can still decrypt the ML-DSA wrapping key.
- Refused attempts (bad CSR, forbidden approval, wrong invite token, failed sign-in) are throttled or refused but not audited; sign-in, logout, downloads and scheduler failures write no audit row.
- A database superuser, or whoever holds the schema owner's credential, can still rewrite the audit chain consistently; keep the exported chain heads somewhere the database administrators cannot write.
- Operators are the platform trust root: an operator who bootstraps a tenant's first admin holds that admin's invite and could complete a hospital two-person action alone (single-operator tenant bootstrap; audited on the system chain). Keep two operators and hand tokens over.
- A tenant needs two independent roots before certificate, policy or account approvals can complete; onboarding recipe in `server/certsvc/README.md` ("Users").
- The TOTP enrolment holder is in memory per process: several instances need sticky routing for the two enrolment steps.
- `make test-cert-sync` (QEMU board check-in against the certsvc stack): PASSED 2026-11-28 at 8e228e0f, 27 steps (`CERT_SYNC_REQUIRE=1 make test-cert-sync`; QEMU and Docker on one host, no board). The role split had broken it (`tools/cert_e2e` ran certsvc `--no-deps`, so the schema was never migrated before the serving login met it); `tools/cert_e2e/stack.py` now runs the one-shot `migrate` service and this run exercised the fix. Caveat: the kernel was built from a checkout that also held unrelated uncommitted GUI/display edits. Board gate G6 remains pending.
- No e-mail delivery of invite tokens and no WebAuthn; TOTP secrets are stored in plaintext; `sslmode=verify-full` is not enforced under prod.
- `tools/compliance/generate_sbom.sh`: fixed 2026-12-12 (cargo-cyclonedx 0.5 flags); the script ran end to end on a macOS host the same day (cargo-cyclonedx 0.5.10: root and certsvc, CycloneDX 1.5 + SPDX 2.3, both parse). Not yet run on a CI runner.
- The root repository's dependency review was remediated on 2026-12-03: `cargo deny check` and `cargo audit --deny warnings` now PASS with no advisory ignores. RSA 0.10, P-256 0.14, curve25519-dalek 5.1, patched constant-time arithmetic, `heapless` 0.9.4, non-yanked wasmi/spin, and safe `serde-saphyr` replaced the affected crates. The 8 CMS/OpenSSL and 29 TLS tests pass; `gitleaks git --redact` found no committed secrets. A same-day EL0 review also closed forged-TTBR0 spawn, arbitrary physical-frame free, unvalidated legacy-pointer, and signed-driver capability/ACL escape paths. Host regressions cover the new refusals; full three-boot QEMU confirmation remains pending.
- Residual risks (final whole-branch review 2026-11-27): identity proofing rests on whoever hands over an invite token (an honest approver who hands a token to an address the requester controls creates an "independent" account); the database guards are defence in depth against a compromised service, which can still forge audit rows (the chain proves order, not truth); `refuse_root` matches only the policy named `root`; blocking signer calls can outlive the 45 s shutdown grace (Compose allows 60 s); `user_requests.payload` keeps a removed account's address; TOTP secrets are stored in plaintext at rest; `sslmode=verify-full` is not enforced; sign-ins and refused attempts are not audited.

## EFS2 v6 rollout rule - release gate (2026-11-27)

A kernel older than c5acdf3f FORMATS an EFS2 volume it cannot read, and a v6 kernel migrates the shared volume to format v6 once its slot is confirmed. The kernel cannot see which build the other A/B slot holds, and no failed OTA is needed to boot it: the first-stage skeleton boots slot A on ANY failure to read the boot-control block, so on a device whose active slot is B a single storage glitch can run slot A's kernel. Therefore the first release that writes format v6 must be preceded by a never-format release (at or after c5acdf3f) installed in BOTH slots, or be confirmed in both slots, on every device that receives it. The migration gate (`ota_boot_reconcile::fs_migration_gate`, `docs/architecture/efs2-format-v6.md`) narrows the window (no migration on a trial boot, on a boot whose running slot is not the active one, or on a boot the kernel knows to be a trial) but is not a substitute for the rule; there is no code backstop yet. Host- and QEMU-tested only, not board-verified. Release step: `docs/development/releases.md`.

## Blockers Before Release

1. External TLS and crypto audit

The refreshed threat model treats the custom TLS implementation as a production blocker. That needs a third-party audit and closure of any findings before release.

2. Production provisioning inputs

The current checked-in `branding.yaml` is a development configuration. Production release requires device-specific TLS certificate/key paths, a persistent SSH host key, and `fs_key_persistence_strategy: "provisioned-hmac"` with manufacturing-time root secret injection.


Procedure (2026-12-12): [docs/deployment/FACTORY_PROVISIONING.md](deployment/FACTORY_PROVISIONING.md) with the env template `deploy/production/device.env.example`; the gate takes the same `NEXUSAI_*` overrides as `build.rs` (`scripts/production-readiness-checks.sh --device-env=FILE`) and refuses a self-signed device certificate. It does not close blocker 8 (the seed is still on the card).

3. Documentation reconciliation

Release documentation must continue to agree on status, assumptions, commands, binary names, and sign-off requirements as the gate evolves.

4. Hardware-rooted deployment story

The current repo documents simulated or accepted-risk paths for items such as the monotonic counter and IOMMU isolation. Production release requires a target-specific trust story for secure boot, key storage, rollback protection, and DMA-capable peripherals.

5. Release artifact discipline

The repo needs a documented release process covering signed artifacts, dependency/CVE review, SBOM/SPDX generation, version pinning, and auditable release approvals.

6. Soak and recovery evidence

Production release needs repeatable evidence for long-running stability, reboot persistence, OTA rollback, SSH recovery, and encrypted-storage recovery on the intended deployment target.

7. Platform safety evidence

Release needs board evidence in `docs/evidence/board/manifest.json` (schema `nexusai-board-evidence/1`, each entry with its serial log) that a hung kernel is reset by the hardware watchdog (`watchdog_reset_recovers`), a panic persists its reason and resets (`panic_persists_reason_and_resets`), `reboot` resets the RK3588 (`reboot_command_resets`), wall-clock time is set from NTP/RTC (`wallclock_set_from_ntp`) and a thermal trip throttles (`thermal_trip_throttles`). `make verify-production-readiness` reports each missing check as a BLOCKER (added 2026-09-29, CI gap plan Task 18; owners FAULT, TIME, SOAK).


Tooling (2026-12-12): `make image-orangepi-5b-safetytest` builds the full 5B image of the commit under test with the first-stage watchdog armed (`SKELETON_WDT=1`) and the test-only fault verbs; `make board-safety-checks UART_PORT=...` (`tools/board_safety_checks.py`) runs the checks over the serial console, keeps every transcript under `docs/evidence/board/logs/` and appends the manifest entries. Two gaps the tooling exposes, both open: `thermal_trip_throttles` cannot pass because the kernel has no thermal throttling policy (`cpu_boost.rs` is one-shot; the script records it as fail with that reason), and shipped 5B images do not arm the hardware watchdog (`SKELETON_WDT ?= 0` since the 2026-10-02 reboot loop), so a passing `watchdog_reset_recovers` on the safety test image must be followed by turning the watchdog on in the shipped image.

8. FS key seed off the medium (2026-11-27, crypto review C-1)

On `provisioned-hmac` images (every Orange Pi 5B image) the EFS2 root seed is compiled into the kernel image (`build.rs` `FS_KEY_PROVISIONING_SEED`) on the SAME card as the volume. Anyone holding the card can extract it and derive both EFS2 keys: every file, name, the audit chain and the user store are readable and forgeable, format v6 included. The seed file (`.state/fs_key_seed.bin`) is created once per build host and the HKDF info (`branding.yaml` `device_id`, `serial_number`, `manufacturer`, `model`) is the same for every board built from one branding file, so one build host is one fleet key: every card shares the data keystream, and a record or extent copied from one card verifies on another (the v6 volume id stops records only). Release requires the seed to live off the medium (secure element, eFuse/OTP or TPM; CR-006) and to be unique per device. Until then at-rest encryption protects nothing against a stolen card on these images; format v6 fixes only the keyless metadata leak (P-1).

9. EFS2 salvage path (board fleets, 2026-11-27, binding final review I-1)

The replay rule fails the mount when a record of the current generation is unreadable while a later one is intact (a hole). A legitimate log never trips it only if the card never loses or reorders an acknowledged write; if it does (SD FTL behaviour on power loss, paired-page corruption, retention or read-disturb errors), the device boots degraded on every boot. Since 2026-11-27 the local console can read the committed prefix (the records before the hole) back READ-ONLY with `fs salvage status | mount CONFIRM | ls | cat | copy | off` instead of only `format fs CONFIRM`, which destroys the volume: the view is a separate instance read only by those local-console verbs (SFTP, Python, agents and kernel config loads keep the live RAM store; its names and bytes never reach the console log or command history; system and secret trees are never read out; an unreadable slot ends the prefix instead of blocking it), nothing is written to the device, storage stays OFF, each verb is audited, nothing survives a reboot (docs/architecture/efs2-format-v6.md "Salvage"). Still open: records after the hole are counted, never merged (the state shown is the one before the hole); salvage recovers inline files (3993 bytes or less) ONLY — recordings and every extent-backed file are not recoverable on the device, by owner ruling: extents carry no integrity tag and a lost unlink plus a torn data-first write can put another patient's bytes under a file's name; the fix is per-extent authenticated encryption bound to volume, inode, generation and offset (a format change, open), and unverified recovery belongs in a host forensic tool on an imaged card (provisioned-key builds only, open); the migration-stage salvage is untested; the only way out is `fs salvage cat` or a copy into the RAM store (USB export stays refused); there is no host dump tool (possible only on `provisioned-hmac` builds). Evidence is host and QEMU only (tests/efs2_salvage_tests.rs, tools/qemu_harness/scenarios/efs2_salvage.py); not board-verified. Not a blocker for QEMU or a single bench board; a blocker before any board fleet relies on EFS2.

## Blockers surfaced by the 2026-09-29 gap review

Source: `docs/OS_GAP_REVIEW_2026-09-29.md` (top-15 gaps). Each blocker has a workstream plan under `docs/superpowers/plans/2026-09-29-gap-*.md`. Several were implemented on 2026-09-29 and are QEMU-verified; they stay blockers until the Orange Pi 5B evidence exists (Blocker 7 lists the board checks the gate reads).

10. Trusted wall-clock time

Implemented (TIME-001): RTC seeding, SNTP discipline with source agreement and step limits, wall-clock audit/HL7 stamps, monotonic session/MFA timers, fail-closed consumers. Open: SNTP is unauthenticated (no NTS) and the HYM8563 RTC path awaits board verification (TIME).

11. Defined fault response

Implemented (AVL-001): watchdog armed at boot, persisted reset reason, panic / fatal-trap reset or safe hold; QEMU-verified. Open: RK3588 watchdog/reset board evidence (FAULT).

12. Service availability during normal use

Implemented: the service pump keeps SSH and the four medical listeners serviced while a GUI window is focused, Python runs or the LLM decodes; half-open TCP slots expire. QEMU-verified; board verification pending (SVC).

13. Real-LAN networking

Implemented: routing by the DHCP lease or a static configuration instead of QEMU's 10.0.2.2 (QEMU-verified; board verification pending). Wi-Fi on the Orange Pi 5 Plus joins a network and transfers data on the board (owner-reported 2026-12-21; WPA2/3-Enterprise is host-tested only). Open: IPv4 only; cellular has no data path; Bluetooth LE (central) is tested against a simulated controller in QEMU; on an Orange Pi 5 Plus scan, connect, read and notifications ran against one test sensor on 2026-12-30, while pairing and the signed policy have not run on a board, and nothing is SIG-qualified (docs/development/bluetooth.md) (NET, NETSTK).

14. Key roles and entropy

Implemented: separate key-role slots (OTA verify, TLS, SSH admin/policy) and a CSPRNG seeded from the RK3588 TRNG or FEAT_RNG that fails closed. Open: the TRNG path and per-device provisioning await the board batch (KEYS, ENT).

15. Real-boot-medium OTA

Implemented (re-checked against the code 2026-12-12): delivery, read-back and boot-control (BCB) I/O go through `block_dev::boot_medium()`, which is the RK3588 boot SD under `soc-rk3588` + `blk-tf-sdmmc` and virtio-blk on QEMU; the first-stage skeleton reads the same BCB pair from the SD; boot confirmation has a health gate (`ota_health.rs` + `ota_probation.rs`, a mandatory task on every build: confirm after the required checks hold for the stable window, otherwise abandon the slot and reset). QEMU-verified (`make test-ota-delivery`, `make test-ota-ab`).

Open: no OTA board evidence exists (stage, boot, confirm and rollback on a 5B, the watchdog-driven rollback, DWMMC write/flush durability); the fetch transport is plain HTTP (the artifact signature is verified, the transport is not authenticated; OTA-10); the skeleton has no fallback when a slot fails to load (OTA-11, `boot/rk3588-skeleton/src/bootctl.rs`); no resumable fetch (OTA-12); no board rehearsal image target (OTA-15) (OTA).

### 2026-10-11 — `cpufeatures::sha256` silently truncated inputs over ~1900 bytes — FIXED

Found while building OTA-8b's QEMU multi-boot A/B test harness (`tools/qemu_harness/scenarios/ota_ab.py`, `make test-ota-ab`), not by a security review. `src/kernel/cpufeatures.rs`'s old `sha256()` dispatched to either `sha256_hw()` (ARM SHA2-NEON) or `sha256_sw()` (portable fallback) depending on `FEAT_SHA2` detection — both copied the ENTIRE padded message into a single fixed 2048-byte stack buffer before hashing, with the real message capped at `min(input.len(), 1900)` bytes, UNCONDITIONALLY on either path, and silently returned the wrong digest for any longer input. `hmac_sha256()` had the same class of bug: its own inner buffer could hold up to 1984 payload bytes, but it then called the same capped `sha256()` over `64 + payload_len` bytes, so the effective truncation cap was lower than the raw buffer size suggested — roughly 1836 payload bytes (`1900 - 64`).

Impact (historical): `ota_doorbell::verify_readback` calls this function on every just-written OTA candidate-slot image, so any real OTA image over ~1900 bytes deterministically failed "post-write readback digest mismatch" — this blocked every real-world OTA update on any build where `FEAT_SHA2` is present (QEMU `-cpu max`; plausibly real RK3588 silicon) and was previously untested because no existing QEMU OTA fixture image was ever larger than 64 bytes. Never affected TLS, the audit chain, the filesystem, or sshd — those all use the separate, correct `crypto::sha256` (the real `sha2` crate), not `cpufeatures::sha256`.

**Fixed 2026-10-11** on branch `fix-cpufeatures-sha256`: `sha256_hw`/`sha256_sw` (and the new shared `sha256_prefixed` helper `hmac_sha256` now uses) stream full 64-byte blocks directly out of the input slice with no length limit at all — the old single-fixed-buffer design is gone; only the final partial block plus the padding/length trailer still uses a small, fixed (128-byte) local buffer, which is a correctness-neutral implementation detail of the SHA-256 padding scheme, not an artificial cap. Verified by: (1) cross-checking both the hardware (NEON) and software paths against Python's `hashlib`/`hmac` reference for 28 input lengths spanning every old boundary (1835–1985, 2047–2048, and up to 100,000 bytes) — bit-exact match on every length, on both paths; (2) a direct end-to-end repro under QEMU staging the original 4096-byte `tests/fixtures/ota/ota2_image.bin` via `ota fetch`, which now succeeds (`ota: candidate staged`) instead of failing with "readback digest mismatch"; (3) two new long-message known-answer vectors (5000 bytes, re-verified with Python) added to `crypto_kat.rs`'s power-on self-test, closing the gap this incident surfaced — every prior vector there was 56 bytes or shorter, so the self-test could never have caught this class of regression before.

## Minimum Exit Criteria

Release should stay blocked until all of the following are true:

- External TLS and crypto audit is complete, with findings fixed or explicitly accepted by sign-off.
- One reproducible release build command is documented and exercised in CI.
- `make verify-production-readiness` passes without `--allow-blockers`.
- Release docs are internally consistent across [README.md](../README.md), [SECURITY.md](../SECURITY.md), [docs/PRODUCTION_DEPLOY.md](PRODUCTION_DEPLOY.md), and the compliance/threat-model documents.
- The target hardware trust assumptions are documented and validated.
- Soak, recovery, and rollback evidence is captured for the intended release target.
- CI evidence (dist/evidence/ci-results.json) for the release commit shows passing host tests, feature-matrix builds and QEMU suites; a source-string marker is never counted as a pass.

## Practical Next Steps

1. Treat the TLS audit as the first release blocker and schedule it before any readiness claim is made.
2. Replace the development provisioning values in `branding.yaml` with production provisioning inputs for the intended target.
3. Add release evidence: SBOM/SPDX, dependency/CVE review, soak logs, OTA rollback logs, and signed artifact records.
4. Choose a concrete release target, such as QEMU virt only or a specific hardware board, and write target-specific hardening and recovery evidence for that surface.
