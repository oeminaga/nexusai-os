# Medical mTLS end-to-end test environment

Host-side end-to-end tests for the four TLS 1.3 medical listeners in the
NexusAI kernel, all of which require mutual TLS:

| Listener            | Port  | Feature flag  | Check |
| ------------------- | ----- | ------------- | ----- |
| FHIR (HTTPS)        | 8443  | `fhir-r4`     | GET `/fhir/metadata` + `/fhir/DeviceDefinition` → 200 + `resourceType`; anonymous GET → 401 |
| MLLP (HL7 v2)       | 2575  | `mllp`        | framed ORU^R01 (with PID, OBR, OBX) → framed ACK with `MSA|AA` |
| DICOM SCP           | 11112 | `dicom`       | A-ASSOCIATE-AC, C-ECHO-RSP (0x8030, status 0), A-RELEASE-RP; then C-STORE and Study Root C-FIND on a second association (see "DICOM checks") |
| IEEE 11073 manager  | 11073 | `ieee-11073`  | AARE(accepted), RORS for a confirmed scan report, RLRE |

The `medical-device` Cargo bundle enables all four.

## Quick start

```bash
make test-medical-e2e          # thin wrapper for the script below
# or directly:
bash tools/medical_test_env/run_e2e.sh
```

A full run takes a few minutes (kernel build + TCG boot + four suites).
`REGEN=1 bash tools/medical_test_env/run_e2e.sh` wipes and regenerates all
key material first.

## Prerequisites

- `qemu-system-aarch64` on PATH (`make deps-macos`).
- The project venv `.venv/` with the `cryptography` package
  (`.venv/bin/pip install cryptography`) — used for Ed25519 key/certificate
  generation and ZTPN pinfile signing.
- OpenSSL ≥ 3.5 with ML-DSA-65 and an OpenSSL-backed Python 3 for the clients
  (Homebrew `python3` or the venv). The macOS system `/usr/bin/python3` links
  LibreSSL and is refused by `clients.py` with an explicit error.

## What each piece does

- `provision.py` — one-shot, idempotent provisioning into
  `.state/medical_test_env/`:
  - draws (or reuses) a 32-byte Ed25519 seed `S` (`device_seed.bin`). The
    device TLS identity is `device_tls_key.pem` + `device.crt` (or the P-256
    pair with `TLS_IDENTITY_ALG=p256`), embedded at build time via
    `NEXUSAI_TLS_KEY_PEM_PATH` / `NEXUSAI_TLS_CERT_PEM_PATH`; clients verify
    the server against `device.crt` (KEYS-5, 2026-09-29);
  - generates ML-DSA-65 device and client certificates (`device_mldsa65.crt`,
    `device_tls_key_mldsa65.pem`, `client.crt`/`client.key`; private keys never
    leave `.state/`). Ed25519/P-256 device identities are migration-only;
  - writes `/etc/zt_client_pins.bin` — ZTPN v2 pinning SHA-256(client cert DER),
    signed by the separate Ed25519 + ML-DSA-65 pin-manifest keys. The kernel
    verifies slots `0xD605` and `0xF707` from `NEXUSAI_PIN_VERIFY_PUBKEY` and
    `NEXUSAI_PIN_MLDSA65_PUBKEY_PATH`;
  - writes `/etc/zt_cert_scopes.bin` — one 40-byte record granting the client
    `SCOPE_FHIR_READ | SCOPE_FHIR_GRAPHQL | SCOPE_DICOM_QUERY |
    SCOPE_FHIR_PATIENT_READ` (mask `0x1D0000`), with hybrid NXSC v2
    detached signatures; no migration override is used by default;
  - stages all of it into an encrypted EFS2 virtio-blk image
    (`medical-test.img`) via `tools/stage_nexusai_fs_image.py`, keyed with
    the same provisioned FS seed the kernel build uses
    (`NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`,
    `.state/fs_key_seed.bin`).
- `run_e2e.sh` — provisions, builds the kernel with
  `NPU_FEATURE=medical-device DISPLAY_FEATURES=display-virtio-gpu`, boots
  QEMU `virt` with slirp `hostfwd` for the four ports (default ports with
  busy-port fallback), waits for the `NexusAI OS: uart cli ready` banner
  **and** the `dhcp lease acquired` line (clients that connect during
  network bring-up stall mid-handshake), runs the client suites, tears
  QEMU down, and exits non-zero on any failure. Logs land in
  `.state/medical_test_env/logs/`.
- `clients.py` — stdlib-only (`ssl` + `socket`) protocol clients; prints
  `[PASS]`/`[FAIL]` per check and a per-suite summary.

## What the checks prove

- The TLS 1.3 stack negotiates hybrid X25519MLKEM768 with stock OpenSSL
  clients and ML-DSA-65 CertificateVerify in both directions.
- The mTLS gate end-to-end: client cert pin (SHA-256 of DER against the
  signed ZTPN manifest) + client CertificateVerify proof-of-possession.
  The FHIR 401 negative check proves a TLS session without a client cert is
  established but refused at the route gate (`https.rs require_mtls`).
- The FHIR scope policy (`zt_cert_scopes.bin`) authorises read routes.
- MLLP/DICOM/11073 application protocols actually parse and answer live
  traffic over the same mTLS channel.
- MLLP: the message posted is `fuzz/corpus/hl7_parser/seed_oru_r01.bin`.
  The corpus is git-ignored; regenerate the seed from the kernel builder
  with `tools/fuzz_seed_hl7.rs` (command in its header) on a fresh checkout
  or after a builder change.  Since 2026-12-12 the listener reads an
  `ORU^R01` in full, so the seed must hold an `OBR` (it does); an `ORU^R01`
  without one is answered `AE` "Required segment missing".

## DICOM checks

Added 2026-12-12. All data is synthetic (a 2x2 8-bit MONOCHROME2 Secondary
Capture, made-up names, ids and UIDs) and deterministic, because
`run_e2e.sh` runs the suite several times in one boot and every step must
give the same answer each time. If the object bytes in `clients.py` are
changed and an old `medical-test.img` is reused, the first store answers
0x0111: delete the image.

Association:

- contexts for Secondary Capture and Study Root FIND are accepted with
  Implicit VR Little Endian; a Secondary Capture context offered with
  Explicit VR Little Endian only is accepted too (since
  2026-12-12), one offered with JPEG 2000 only is accepted too
  (since 2026-12-23), and one offered with big endian only is refused;
- the A-ASSOCIATE-AC is walked to its end with length checks: maximum PDU
  length (0x51) present, Implementation Class UID (0x52) and Implementation
  Version Name (0x55) equal the kernel constants.

C-STORE (command field 0x8001 checked each time):

| Step | Expected status |
| ---- | --------------- |
| SOP Instance UID longer than 28 characters | 0x0000 |
| second instance, data set split over two P-DATA PDUs | 0x0000 |
| SOP Instance UID of 28 characters or fewer | 0x0000 |
| the same bytes again (long and short UID) | 0x0000 |
| different bytes under a stored UID | 0x0111 |
| data set names another SOP Instance UID than the command set | 0xA900 |

C-FIND. Every query checks that the responses are well formed (context,
command field 0x8020, message id, identifier on pending responses only),
that the final status is 0x0000, that every pending response carries all
requested keys and a Retrieve AE Title, and that (0008,0052) names the
level.

| Query | Expected matches |
| ----- | ---------------- |
| STUDY, all keys empty | includes both test studies |
| STUDY, exact PatientID | exactly study 1, with the stored name, id and date |
| STUDY, PatientName `E2E^SYNTHETIC*` | exactly both studies |
| STUDY, StudyDate `20240101-20241231` | exactly study 1 |
| STUDY, StudyDate `20250101-` | exactly study 2 |
| SERIES of study 1 | exactly one series (two instances, one response) |
| SERIES, all keys empty | includes both series |
| IMAGE of one series | exactly its two instances |
| IMAGE, all keys empty | includes all three instances |
| IMAGE by SOP Instance UID | one match, InstanceNumber still 1 (the 0x0111 attempt changed nothing) |
| IMAGE by the UID refused with 0xA900 | none, status 0x0000 |
| PATIENT level | none, status 0xA900 |
| STUDY with ReferringPhysicianName set (unsupported key) | none, status 0xC001 |
| STUDY by PatientID after the two refusals | exactly study 2 |

Then A-RELEASE-RQ is answered with A-RELEASE-RP.

Not checked: the stored file itself is not read back off the device, so the
Part 10 header is covered by the host tests only
(`cargo test --target host-tuple --test dicom_file_tests`); C-CANCEL; the
match and store-size limits. Failure details print statuses, counts and
UIDs, never a returned value.

The client waits 15 s for each response. The listener does file-system work
only on passes from the main loop, the GUI loop or the Python VM hook, so a
scenario that keeps the device elsewhere for longer than that fails a store
or a query here.

## Troubleshooting

- **Ports busy** — the script auto-increments from the defaults (up to
  +99). The chosen ports are printed at startup.
- **All clients rejected (strict-mode lockout)** — the pin manifest is
  missing, malformed, mis-signed, or the kernel was built with a different
  `NEXUSAI_PIN_VERIFY_PUBKEY` than the staged pin-signing key. Re-run with
  `REGEN=1`, or check `logs/serial.log` for `client_pin_manifest` audit
  lines.
- **TLS handshake fails instantly from macOS system Python** — LibreSSL;
  run through `run_e2e.sh` (which uses `.venv/bin/python3`) or an
  OpenSSL-backed Python.
- **Boot hangs before the banner** — check `logs/serial.log`; the HIPAA
  seed gate requires the provisioned FS key seed (handled by the script).
- **Stale kernel after key regen** — `build.rs` tracks
  `NEXUSAI_PIN_VERIFY_PUBKEY` / `NEXUSAI_TLS_*_PATH` via
  `rerun-if-env-changed`, so changed key material triggers a rebuild.

## Kernel defects this harness surfaced (all fixed 2026-09-12)

The first live runs against stock OpenSSL 3.6 exposed four latent bugs that
kernel-only testing never reached:

1. `tls.rs` ClientHello `key_share` parsing only inspected the FIRST share —
   OpenSSL ≥ 3.5 leads with the X25519MLKEM768 hybrid, classical X25519
   second, so every modern OpenSSL client got `handshake_failure`. The parser
   now walks all shares.
2. `tls.rs` derived the Finished verify_data key from the AEAD traffic *key*
   instead of the handshake traffic *secret* (RFC 8446 §4.4.4) — wrong in
   both directions but self-consistent, so only an independent peer noticed
   (`decrypt_error`). Fixed via retained `hs_write/hs_read_secret`.
3. `tls.rs` derived the application traffic secrets from the running
   transcript AFTER the client's second flight had been folded in — RFC 8446
   §7.1 wants Transcript-Hash(CH … server Finished). Fixed via the
   `ap_transcript` snapshot taken in `send_finished`.
4. `https.rs` dispatched the first request before the mTLS session-binding
   block ran in the same poll cycle, so every fast client's first request
   401'd with "Session identity mismatch". Application data is now processed
   after the binding block.

All key material lives only under `.state/medical_test_env/` (gitignored
via `.state/`) and is never printed to logs.

## Adversarial ClinInject mode

`make test-clininject-lab` sets `E2E_ADVERSARIAL=1` on this same provision/build/boot
path, then runs `tools/clininject/lab/qemu_adversarial.py` instead of the baseline suites
and the extra KeyUpdate/PQC probes. Its loopback-only downgrade, trust, framing, traversal,
injection, malformed-PDU, and post-attack liveness cases are recorded in
`logs/adversarial-results.json` with `proof_of_security: false`. See
`tools/clininject/lab/README.md` for scope and limitations.

Usage guide: `docs/development/medical-listeners.md`.

## Site recordings

`make record-medical-listeners` (`E2E_RECORD=1`) boots the same environment
with a serial FIFO and a `lab-no-mfa` kernel, runs
`tools/site/record_medical_listeners.py capture` (one scripted exchange per
listener plus the console views of the received records; every request, reply
and console line goes to `.state/medical_test_env/listeners-transcript.json`
with the sign-in password masked) and then `render`, which draws the
transcript into `docs/site/media/nexusai-{fhir,hl7,dicom,ieee11073}-qemu.mp4`
and a poster each. All data is synthetic. A reply that is not the expected one
fails the run before anything is drawn. It always provisions afresh
(`REGEN=1`), so the stored DICOM objects are only the two it sends.

## DICOM with an independent toolkit

`make test-dicom-toolkit` (2026-12-23) runs `dicom_toolkit_e2e.py`:
pynetdicom and pydicom, pinned in `dicom_toolkit_requirements.txt` and
installed once into `.state/dicom-toolkit-venv`. `clients.py` was written
from the same reading of the standard as the kernel; this client was not.
It covers what `clients.py` does not: a client that offers its whole storage
class list, real CT, MR and ultrasound files in each transfer syntax, a
query with 130 matches, C-CANCEL, C-GET, the worklist and the operator
switch.
