# IEC 62304 Software Safety Classification

**Document ID:** IEC62304-CLASS-001
**UCF Control:** CLASS-001
**Version:** 1.0
**Date:** 2026-05-06
**Status:** Active
**Owner:** Quality / Regulatory (deferred to org bootstrap)
**Frameworks:** IEC 62304:2006+A1:2015 §4.3, ISO 14971:2019, IEC 81001-5-1 §5.1, FDA premarket cybersecurity guidance §II.B

---

## 1. Purpose

This document declares the software safety classification of NexusAI OS in accordance with **IEC 62304:2006+A1:2015 §4.3** ("Software safety classification"). The classification determines the scope and rigor of software-development-process activities required (development planning, architectural design, detailed design, unit/integration testing, system verification, configuration management, problem resolution).

Per IEC 62304 §4.3, the manufacturer shall:

- Assign each software item to a software safety class (A, B, or C) based on the possible effect on the patient, operator, or other persons resulting from a hazard to which the software item can contribute.
- Document the rationale for each classification.
- Re-evaluate classification when the intended use changes or new hazards are identified.
- Apply the highest safety class of any software item to the overall software system unless effective segregation between classes is implemented and justified (§4.3 Note 2).

Definitions (IEC 62304 §4.3):

- **Class A:** No injury or damage to health is possible.
- **Class B:** Non-serious injury is possible.
- **Class C:** Death or serious injury is possible.

This document is a primary input to the Risk Management File (`RISK_FILE_14971.md`) per **IEC 81001-5-1 §4.6** integration of safety and security risk processes.

---

## 2. Scope

NexusAI OS is a bare-metal AArch64 operating system with a Rust kernel and an embedded MicroPython application runtime. The OS is deployed in clinical / medical workflows in the following intended uses:

1. **Medical imaging pipeline** — DICOM ingestion, image processing (filters, segmentation), display, and persistence in clinical PACS workflows.
2. **Clinical data interoperability** — FHIR R4 and HL7 v2.5.1 messaging (lab results, observations, orders) across hospital information systems via MLLP / HTTPS / IEEE 11073 transports.
3. **Audit and access control for protected health information (PHI)** — audit logging that supports the HIPAA audit-controls safeguard, role-based access control, and cryptographic protection of PHI at rest and in transit.
4. **Embedded clinical-decision-support utilities** — when explicitly enabled by a customer, an LLM runtime may surface evidence-based suggestions to a clinician (advisory only — clinician retains diagnostic authority).

This classification covers **all software items shipped as part of NexusAI OS** including the kernel, drivers, MicroPython runtime, and bundled Python modules. Customer-developed Python applications are out of scope and must be classified by the customer per their own intended use.

---

## 3. Per-Component Classification Table

The classification below applies the IEC 62304 §4.3 decision rule to each major software item. The "Rationale" column states the worst credible harm that could result from a failure of that item, before any risk-control measures.

| # | Component (path) | Functional area | Class | Rationale (worst credible harm) |
|---|------------------|-----------------|:-----:|----------------------------------|
| 1 | `src/kernel/medimg.rs` | Medical-imaging pipeline (filters, segmentation, DICOM I/O) | **C** | Failure (corrupted pixels, mis-scaled bit depth, mis-windowed display) could result in serious injury via misdiagnosis from corrupted imaging analysis. |
| 2 | `src/kernel/dicom.rs` | DICOM parser / serializer | **C** | Same — feeds clinical decision; mis-parse of pixel data, photometric interpretation, or pixel-spacing tags could lead to wrong measurements and misdiagnosis. |
| 3 | `src/kernel/fhir.rs` | FHIR R4 JSON builders | **B** | Failure could result in non-serious injury (inaccurate lab/observation values delivered to ordering clinician; clinician uses prudent judgment + back-office reconciliation; harm is bounded). |
| 4 | `src/kernel/hl7.rs` | HL7 v2.5.1 builders | **B** | Same. |
| 5 | `src/kernel/mllp.rs` | MLLP transport for HL7 | **B** | Same — transport-layer issue could drop / duplicate clinical messages. |
| 6 | `src/kernel/ieee11073.rs` | IEEE 11073 device-data interop | **B** | Same — vital-signs telemetry from a connected medical device. |
| 7 | `src/kernel/crypto.rs` | Cryptographic primitives (AES-GCM, HMAC, PBKDF2) | **B** | Failure → PHI breach (regulatory + reputational); no direct patient injury, but degraded confidentiality of sensitive health data. |
| 8 | `src/kernel/crypto_backend.rs` | Backend trait / dispatch | **B** | Same. |
| 9 | `src/kernel/key_hierarchy.rs` | Key-derivation hierarchy | **B** | Same. |
| 10 | `src/kernel/audit.rs` | HIPAA audit log | **B** | Failure → compliance/legal risk (HIPAA breach-notification, FDA enforcement action); no direct patient injury, but post-incident root-cause analysis is impaired. |
| 11 | `src/kernel/rbac.rs` | Role-based access control | **B** | Failure → unauthorized access to PHI; not direct injury, but breach of confidentiality and possible downstream care decisions polluted. |
| 12 | `src/kernel/security_config.rs` | HIPAA configuration + SecureVault | **B** | Same. |
| 13 | `src/kernel/ssh*.rs` | SSH client/server | **B** | Failure → PHI in transit exposure. |
| 14 | `src/kernel/tls*.rs` | TLS 1.3 client | **B** | Same. |
| 15 | `src/kernel/https*.rs` | HTTPS client | **B** | Same. |
| 16 | `src/kernel/webhook.rs` | Outbound secure webhooks | **B** | Same — used to deliver FHIR/HL7 over HTTPS+HMAC. |
| 17 | `src/kernel/wm.rs` | Window manager | **A** | UI-rendering issues → no patient harm (clinician sees garbled GUI, escalates / restarts; does not act on displayed data). Note: when imaging is rendered through `wm.rs`, the imaging pixel data has already been computed by Class-C `medimg.rs`; `wm.rs` is a transparent display surface. |
| 18 | `src/kernel/font.rs` | Text rendering | **A** | Same. |
| 19 | `src/kernel/bmp.rs` | BMP image decoder (UI assets only) | **A** | Used for GUI assets, never for clinical imaging. |
| 20 | `src/kernel/gles2.rs` + `src/kernel/glsw.rs` + `src/kernel/glsl.rs` | OpenGL ES 2.0/3.0/3.2 API (VirGL host-GPU backend + CPU software backend + GLSL→TGSI compiler) — UI graphics | **A** | Same — UI graphics. |
| 21 | `src/kernel/llm_*.rs` (runtime, tokenizer, etc.) | LLM inference | **B** if used for clinical decision support; **A** otherwise | Conservative default = **B**. Any deployment that exposes LLM output to a clinician for use in a diagnostic / treatment context is classified B (non-serious injury possible if hallucinated suggestion is followed without critical review). LLM is advisory; clinician retains diagnostic authority and is required by labeling to verify recommendations. |
| 22 | `src/kernel/wifi*.rs` | Wi-Fi stack | **A** | Connectivity issues → degraded function (telemetry / EHR sync delays); no direct patient harm — operator falls back to wired or postpones non-urgent sync. |
| 23 | `src/kernel/cellular_modem.rs` | Cellular radio | **A** | Same. |
| 24 | `src/kernel/bluetooth_hci.rs` | Bluetooth HCI | **A** | Same; if a Bluetooth-paired medical device feeds clinical data, the data-handling code path is in components (3)–(6) and inherits their class. |
| 25 | MicroPython runtime + bundled `_kernel` / `_gui` / `_fhir` / `_hl7` modules | Application platform | **highest of any module's class** | The runtime executes Class-C imaging code paths (via `_medimg`) and Class-B interop paths (via `_fhir`, `_hl7`). Per §4.3 Note 2, the runtime inherits **C** unless segregated. |

### 3.1 Inheritance from data-flow analysis

Per IEC 62304 §4.3, when a Class-A item provides input to a higher-class item, the Class-A item's failure modes that could propagate must be considered. Examples already accounted for:

- `wm.rs` (Class A) renders imaging output from `medimg.rs` (Class C). Because the rendered pixels originate inside `medimg.rs` and are passed through `wm.rs` as an opaque framebuffer blit, `wm.rs` cannot corrupt diagnostically-relevant data — only present a degraded GUI shell. If a future feature has `wm.rs` performing pixel transforms (windowing, LUT) on imaging data, that feature must be re-classified to **C**.
- `bluetooth_hci.rs` (Class A) may transport vital-signs frames to `ieee11073.rs` (Class B). The HCI layer is treated as an opaque byte pipe; integrity is enforced by the IEEE 11073 layer's CRC and sequence-number checks. If link-layer corruption could be undetected by upper layers, this assumption must be revisited.

---

## 4. Hazardous-situation analysis

Detailed hazardous-situation analysis, sequence-of-events, severity × probability estimates, and risk-control measures are maintained in the **Risk Management File** (`docs/compliance/RISK_FILE_14971.md`, UCF SLM-002), consistent with **ISO 14971:2019** and **IEC 81001-5-1 §4.6** integration of safety and security risk processes.

The risk file includes hazards H-01 (corrupted imaging output), H-02 (unauthorized PHI access), H-03 (loss of availability during clinical workflow), H-04 (software-update regression), H-05 (sandbox escape), H-06 (audit-log tampering), H-07 (adversarial ML on imaging analysis), and H-08 (unpatched CVE in deployed fleet). Each hazard is mapped to the software components above and to the cybersecurity risk register (`risks.yaml`).

---

## 5. Software safety class declaration

**The overall NexusAI OS product is declared software safety Class C.**

Per IEC 62304 §4.3 Note 2, the highest safety class of any software item drives the system class unless effective segregation is implemented and justified. Because Class-C imaging components (`medimg.rs`, `dicom.rs`) are present and not segregated from Class-A / B components by hardware-enforced isolation, **the entire NexusAI OS software system is classified Class C for verification-process purposes**.

This declaration is conservative and ensures the most rigorous IEC 62304 process is applied uniformly.

---

## 6. Implications of Class C declaration

Class C requires the full set of IEC 62304 process activities. The following clauses apply:

| Clause | Activity | Status |
|--------|----------|--------|
| §5.1 | Software development planning | Plan documented in `docs/compliance/READINESS_ASSESSMENT.md` and SP-2/SP-3/SP-4 readiness work. |
| §5.2 | Software requirements analysis | Requirements traced via `IEC62304_TRACEABILITY.csv`. |
| §5.3 | Software architectural design with risk-control measures | Architecture documented; risk-control measures from RISK_FILE_14971.md mapped to UCF controls. |
| §5.3.3 | SOUP (Software Of Unknown Provenance) register | SOUP register required — see `Cargo.toml` + `docs/compliance/SOUP_REGISTER.md` (planned, SP-5). |
| §5.3.5 | Segregation of software items of different classes | Currently no segregation — see §7 below. |
| §5.4 | Software detailed design | Per-module design captured in code comments + `memory/` documentation. |
| §5.5 | Software unit implementation and verification | `cargo test-host` — 83 host-target unit tests as of 2026-04-08. |
| §5.6 | Software integration and integration testing | Integration tests in `tests/kernel_unit_tests.rs`. |
| §5.7 | Software system testing with traceability | Required at release; matrix in `IEC62304_TRACEABILITY.csv`. |
| §5.8 | Software release | Release process documented in change-control SOP (planned, SP-5). |
| §6 | Software maintenance process | Anomaly resolution + change-control rigor — see `docs/compliance/ANOMALY_LOG.md`. |
| §7.1.2 | SOUP risk management contribution | Each SOUP item evaluated for safety-relevant defects. |
| §8 | Software configuration management | Git + signed releases. |
| §9 | Software problem resolution | Anomaly log + post-market surveillance loop (`POST_MARKET_SURVEILLANCE.md`). |

---

## 7. Segregation strategy (current and future)

### 7.1 Current state

NexusAI OS executes all components — Class A (UI, radios), Class B (interop, crypto, RBAC, transport security), and Class C (imaging) — in the **same address space**. There is no MMU-enforced process isolation between, e.g., the Wi-Fi stack and the DICOM parser.

Per **IEC 62304 §4.3 + §5.3.5**, in the absence of effective segregation, every component is treated at the highest class. This is the basis for the system-wide Class C declaration in §5.

### 7.2 Future architectural option (SBX-001 in SP-2)

The cybersecurity readiness program tracks **SBX-001** ("Sandbox isolation for plugin and lower-class subsystems") as a planned architectural enhancement. Once implemented:

- Class A subsystems (UI rendering, radio drivers) could execute in an isolated sandbox with verified non-interference with Class C subsystems.
- Class B network-stack components could run in their own sandbox with audited interfaces to Class C imaging.
- Per IEC 62304 §5.3.5, this would allow the Class A / B subsystems to be verified at their *own* class, reducing the verification burden on what is currently a uniformly-Class-C codebase.

Until SBX-001 is implemented and a segregation safety case is documented and reviewed, the system-wide Class C declaration stands.

---

## 8. Re-classification triggers

Classification shall be re-evaluated when **any** of the following occurs:

1. **Intended use changes** — e.g., promotion of an LLM feature from advisory to autonomous decision-support; introduction of life-supporting / life-sustaining function.
2. **Major architectural change** — e.g., introduction of MMU-enforced sandbox (SBX-001) potentially *lowering* class for segregated subsystems; introduction of hardware-control function potentially *raising* class.
3. **New hazards identified** — through field reports, complaints, post-market surveillance (`POST_MARKET_SURVEILLANCE.md`).
4. **Per release** — every major version reviews this document under change control.
5. **Regulatory framework change** — e.g., publication of an IEC 62304 amendment, new FDA guidance, new MDR/IVDR Annex.

Re-evaluation is performed by the Quality / Regulatory function and reviewed under the change-control SOP.

---

## 9. Approval

Final regulatory and clinical sign-off is **deferred to organizational bootstrap** (Quality Manager, Medical Director, Regulatory Lead). The following sign-off block is reserved for that activity:

| Role | Name | Signature | Date |
|------|------|-----------|------|
| Software Lead | ________________ | ________________ | __________ |
| Quality Manager | ________________ | ________________ | __________ |
| Regulatory Affairs | ________________ | ________________ | __________ |
| Medical Director / Clinical Lead | ________________ | ________________ | __________ |

---

## 10. References

- **IEC 62304:2006+A1:2015** — Medical device software — Software life cycle processes
- **ISO 14971:2019** — Application of risk management to medical devices
- **IEC 81001-5-1:2021** — Health software and health IT systems safety, effectiveness and security — Part 5-1: Activities in the product life cycle
- **FDA** — Cybersecurity in Medical Devices: Quality System Considerations and Content of Premarket Submissions (2023), §II.B
- Internal: `docs/compliance/RISK_FILE_14971.md` (SLM-002)
- Internal: `docs/compliance/IEC62304_TRACEABILITY.csv`
- Internal: `docs/compliance/UCF_CONTROLS.yaml` (CLASS-001)
- Internal: `docs/compliance/risks.yaml` (cybersecurity risk register, integrated per IEC 81001-5-1 §4.6)
