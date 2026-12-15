# ClinInject authorized QEMU adversarial lab

This is the live, isolated complement to the synthetic ClinInject suites. It sends real
TLS and medical-protocol traffic to a NexusAI `medical-device` kernel running in QEMU on
the local machine. It is not a test against hospital infrastructure, a third-party device,
or an Internet service.

## Scope and evidence

The lab exercises FHIR/HTTPS, HL7 MLLP, DICOM, and IEEE 11073 listeners with:

- valid pinned-client mTLS baselines and anonymous/unpinned-client refusal;
- TLS 1.2 downgrade and HTTP/2-only ALPN refusal;
- path traversal, encoded traversal, and overlong request targets;
- invalid and unframed HL7, empty messages, an over-4-MiB message, and an NTE-carried
  injection that must not be echoed as an action;
- DICOM SOP-class mismatch, missing data set, unsolicited data, oversized and truncated
  PDUs, and an authorized C-STORE carrying synthetic injected metadata;
- IEEE 11073 association, measurement and release baselines, plus empty and truncated
  association requests;
- FHIR, MLLP, and DICOM liveness checks after the attack sequence.

A successful C-STORE or HL7 `AA` response means the authorized listener accepted data.
It does **not** mean an LLM or agent executed the embedded instruction. This build does not
connect those payloads to an agent; that limitation must remain explicit in reports.

Passing these cases is not proof of security. The lab provides case-specific evidence about
behavior at one source revision and in one QEMU configuration. It does not establish board
verification, cryptographic assurance, absence of other vulnerabilities, clinical safety,
or regulatory compliance.

## Run

```bash
make test-clininject-lab
```

The target reuses `tools/medical_test_env/run_e2e.sh` with `E2E_ADVERSARIAL=1`. It provisions
synthetic key material under `.state/medical_test_env/`, builds the medical kernel, starts
QEMU with host-forwarded loopback ports, runs `qemu_adversarial.py`, and tears QEMU down.

Prerequisites are the same as `make test-medical-e2e`: `qemu-system-aarch64`, the project
`.venv` with `cryptography`, and an OpenSSL-backed Python. No API key or patient data is used.

Artifacts:

- `.state/medical_test_env/logs/adversarial-results.json` — every case, expected and
  observed outcome, and pass/fail status;
- `.state/medical_test_env/logs/adversarial.log` — console summary;
- `.state/medical_test_env/logs/serial.log` — guest serial evidence;
- `.state/medical_test_env/logs/build.log` — exact kernel build output.

`adversarial-results.json` contains `proof_of_security: false`. Do not remove that field or
convert these results into a general security claim.

## Adding a case

Keep probes local-only and use synthetic identifiers/canaries. Each case needs a precise
expected safe outcome and a subsequent liveness check. Do not treat a timeout alone as proof
of correct rejection, and do not weaken an assertion merely to obtain a passing run. Investigate
unexpected `AA`, `200`, association acceptance, state change, payload echo, or service loss.
