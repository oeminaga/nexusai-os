# Risk Management File (ISO 14971)

**Document ID:** SLM-002
**UCF Control:** SLM-002
**Version:** 1.1
**Date:** 2026-09-29
**Status:** Active
**Owner:** Quality / Regulatory (deferred to org bootstrap)
**Frameworks:** ISO 14971:2019, IEC 62304:2006+A1:2015 §7, IEC 81001-5-1:2021 §4.6

---

## 1. Purpose

This document is the **Risk Management File** for NexusAI OS, prepared in accordance with **ISO 14971:2019** ("Application of risk management to medical devices"). It catalogues the patient-safety hazards relevant to the device, performs the ISO 14971 risk analysis / evaluation / control / residual-risk loop for each hazard, and integrates with the cybersecurity risk register (`risks.yaml`) per **IEC 81001-5-1:2021 §4.6**.

The file demonstrates that:

1. Patient-safety hazards have been systematically identified.
2. For each hazard, severity and probability are estimated and risk acceptability is decided against a documented matrix.
3. Risk-control measures are specified, traced to UCF controls and code locations, and verified for effectiveness.
4. Residual risk after controls is acceptable, or — if not — a benefit-risk justification is documented.
5. Post-market surveillance feeds back into re-evaluation of the risk file.

---

## 2. Process

The risk-management process for NexusAI OS is the standard ISO 14971 iterative loop:

1. **Risk management plan** — (this document; supplemented by `READINESS_ASSESSMENT.md`).
2. **Risk analysis** — hazard identification (§4 below); estimation of risk per hazard (§5 below).
3. **Risk evaluation** — accept / not-accept against the matrix in §3.
4. **Risk control** — apply technical, organizational, and information-for-safety (labeling) measures.
5. **Residual risk evaluation** — re-rate severity × probability after controls.
6. **Benefit-risk analysis** — for any residual risk that does not reach the acceptable zone after exhausting reasonable controls.
7. **Risk management report** — this document, reviewed at every release.
8. **Production and post-production information** — `POST_MARKET_SURVEILLANCE.md` (PMS-001), `ANOMALY_LOG.md`, complaints handling, vulnerability disclosure (`VULN_DISCLOSURE.md`).
9. **Re-evaluation** — triggers in §9.

Per **IEC 81001-5-1 §4.6**, the cybersecurity risk register (`risks.yaml`) and this patient-safety risk file are mutually cross-referenced. Every cyber risk that is flagged `patient_safety: true` (currently R-004, R-005, R-010, R-016, R-024) appears as an input to the hazardous-situation analysis below.

---

## 3. Risk-acceptability matrix

ISO 14971 evaluates **patient-safety harm**, distinct from the cyber-impact rating used in `risks.yaml`. The matrix below is used throughout this document.

### 3.1 Severity of harm (S)

| Level | Label | Definition |
|:-:|---|---|
| 1 | Negligible | Inconvenience or temporary discomfort; no medical intervention required. |
| 2 | Minor | Temporary injury / discomfort requiring routine medical intervention; full recovery expected. |
| 3 | Serious | Injury requiring professional medical intervention; full recovery expected but workflow disrupted. |
| 4 | Critical | Permanent impairment or life-threatening injury; recovery uncertain. |
| 5 | Catastrophic | Death or permanent total impairment. |

### 3.2 Probability of harm (P = P1 × P2)

| Level | Label | Frequency |
|:-:|---|---|
| 5 | Frequent | > 1 in 100 uses |
| 4 | Probable | 1 in 1 000 to 1 in 100 |
| 3 | Occasional | 1 in 10 000 to 1 in 1 000 |
| 2 | Remote | 1 in 100 000 to 1 in 10 000 |
| 1 | Improbable | < 1 in 100 000 |

P = P1 × P2 where P1 is the probability of the hazardous situation and P2 is the probability that harm follows from the hazardous situation.

### 3.3 Acceptability matrix

| Probability ↓ \\ Severity → | 1 Negligible | 2 Minor | 3 Serious | 4 Critical | 5 Catastrophic |
|---|:-:|:-:|:-:|:-:|:-:|
| 5 Frequent (> 1/100) | A | NA | NA | NA | NA |
| 4 Probable (1/1k–1/100) | A | A | NA | NA | NA |
| 3 Occasional (1/10k–1/1k) | A | A | A | NA | NA |
| 2 Remote (1/100k–1/10k) | A | A | A | A | NA |
| 1 Improbable (< 1/100k) | A | A | A | A | A |

**A** = Acceptable.  **NA** = Not Acceptable — risk control measures are required to reduce probability and/or severity until the residual cell is in the **A** zone, or a benefit-risk analysis is documented.

---

## 4. Hazard identification

The following hazards are relevant to NexusAI OS as defined in `IEC62304_SOFTWARE_CLASSIFICATION.md` §2 (intended use). Each row links to one or more entries in the cybersecurity risk register (`risks.yaml`).

| H-ID | Hazard | Hazardous situation | Harm | Linked cyber risk(s) |
|------|--------|---------------------|------|---------------------|
| H-01 | Corrupted imaging output (DICOM parse error → wrong pixels, wrong scaling, wrong photometric interpretation, wrong measurement metadata) | Clinician makes diagnosis from corrupted image | Misdiagnosis → delayed / inappropriate treatment | R-004, R-024 |
| H-02 | Unauthorized PHI access | Bad actor obtains patient data (records, imaging); insurance / employment harm; downstream care decisions polluted | Privacy harm + treatment harm | R-002, R-007, R-011 |
| H-03 | Loss of availability during clinical workflow | Device crashes or hangs mid-procedure; clinician cannot retrieve study or order | Procedure delay; patient may be moved or anesthesia / sedation extended | R-005 |
| H-04 | Software update introduces clinical regression | New version mis-renders, mis-calculates, or changes default windowing | Misdiagnosis after update | R-010, R-024 |
| H-05 | Sandbox escape → arbitrary kernel control | Plugin (Python module / customer code) executes attacker-controlled code with kernel privilege; can alter readings, exfiltrate data, or destabilize the system | Misdiagnosis or denial of care | R-005 |
| H-06 | Audit-log tampering hides safety-relevant events | Post-incident investigation cannot identify root cause; safety-related anomaly recurs because it was not recognized as such | Repeated harm; regulatory action | R-008, R-022 |
| H-07 | Adversarial ML on imaging analysis | Crafted input (image perturbation) misleads ML model into wrong classification / segmentation | Misdiagnosis | R-016 |
| H-08 | Unpatched CVE in deployed fleet | Known vulnerability persists for weeks because update process is slow / opt-in; attacker exploits during patient care to trigger H-02–H-05 cascade | See cascade | R-010, R-023 |
| H-09 | Clinical message acknowledged but not processed | The MLLP listener returns `MSA|AA` and drops the message body (`src/kernel/mllpd.rs`), so the sending system never retries | Lost result or order → delayed or missed treatment | — |
| H-10 | Clinical and audit records carry wrong time | Until 2026-09-29 HL7 MSH-7/OBR-7/ACK and audit timestamps came from `audit::current_tick()`, an event counter; TIME-001 now stamps wall-clock time and fails closed when the clock is unset, but SNTP is unauthenticated | Results sequenced wrongly; audit evidence unusable | — |
| H-11 | Stored clinical data or audit trail lost | EFS2 reformats the whole volume on any mount error, and under the default key mode the volume key changes every boot | Loss of received studies/results and of the audit trail | R-008 |
| H-12 | Clinical services unavailable during normal UI use | Until 2026-09-29 SSH and all four medical listeners were not serviced while a GUI window was focused, Python ran or the LLM decoded; the SVC service pump now services them in those loops (board verification pending) | Sender time-outs; delayed receipt of results | — |
| H-13 | Device measurement values received but not recorded | The IEEE 11073 manager acknowledges event reports but decodes and persists no measurement values | Missed vital-sign data | — |
| H-14 | Undetected modification of stored images or data | EFS2 data extents carry no integrity tag, so bit flips or tampering are not detected on read | Diagnosis from an altered image | R-007 |
| H-15 | Agent-generated actions change device state without human confirmation | Staged autonomy executes LLM-authored plans and generated Python runs without approval or sandbox by default (SVC bounds its run time since 2026-09-29) | Cascade into H-01..H-06 | R-005, R-011 |
| H-16 | AI detection overlay misleads the operator | A live-video overlay (boxes, mask, generated text) misses a finding, shows a false one, shows a result from another frame, is stale, hides the picture, or stops silently, and the operator relies on it | Missed or wrongly acted-on finding → delayed or inappropriate treatment | R-040 |
| H-17 | Voice interface mishears, misspeaks or acts on the wrong speech (DRAFT 2026-12-10) | A transcript, a spoken answer or a voice-started action differs from what was said or meant | Wrong information used or wrong action taken → delayed or inappropriate treatment; privacy harm | — (none yet) |
| H-18 | Conversational / ambient AI gives wrong, outdated or unsafe content (DRAFT 2026-12-10) | A language-model answer, summary or suggestion is believed, or the AI listens or records where it should not | Wrong clinical decision; privacy harm; cascade into H-15 | — (none yet) |
| H-19 | Measurement sent to an EHR reaches the wrong record or is wrongly believed sent (PROVISIONAL 2026-12-23) | A result released with `medical send` is filed under the wrong patient, filed twice, carries a wrong time or unit, or did not arrive although staff believe it did | Treatment based on another patient's or a wrong value; a needed value missing | R-045 |
| H-20 | An app or the agent files results nobody checked, or misleads with an answer from the records (PROVISIONAL 2026-12-24) | An approved app or the agent sends values of another person without a clinician looking, or an answer about the wrong patient or an incomplete one is relied on | Treatment based on another patient's or an unchecked value | R-047 |
| H-21 | A management profile restarts or locks a device somebody depends on (accepted by the owner 2026-12-27, not board-verified) | A device restarts while a patient depends on it, or its console is locked when somebody has to use it | Monitoring interrupted, or treatment delayed | R-048 |
| H-22 | An app uses readings of the wrong Bluetooth sensor, a policy ends the use of the right one, or an app or the agent sends a wrong value to a Bluetooth device (PROVISIONAL 2026-12-29, widened 2026-12-30) | A sensor of another person or a faked one is paired or used, also by an app with nobody comparing the digits; a sensor stops being usable after a new profile; a device gets a value nobody intended | Decision based on another person's readings, readings missing, or a device set wrongly | R-049 |
---

## 5. Per-hazard records

The records below document the full ISO 14971 analysis for each hazard.

### 5.1 H-01 — Corrupted imaging output

- **Hazardous situation:** A defect in the DICOM parser, the imaging-pipeline filter, or the windowing transform causes the device to display an image that does not represent the patient's anatomy faithfully.
- **Sequence of events:**
  1. Clinician retrieves study from PACS.
  2. NexusAI OS parses the DICOM file (`src/kernel/dicom.rs`) and runs imaging-pipeline filters (`src/kernel/medimg.rs`).
  3. A defect causes pixel-data byte-order swap, mis-scaling of 16-bit → 8-bit, wrong photometric-interpretation handling (`MONOCHROME1` vs `MONOCHROME2`), or loss of pixel-spacing metadata.
  4. Clinician reads the displayed image as if it were correct; reports a diagnosis based on the corrupted image.
- **Severity:** **3 Serious** (misdiagnosis → delayed or inappropriate treatment; clinician's downstream confirmatory workflow — referrals, additional imaging, biopsy — usually catches truly catastrophic errors before irreversible harm, but cases of incorrect immediate treatment are well documented).
- **Probability — pre-control (P1):** Without testing, defects in a complex parser are **Probable** (4): historical defect rates in DICOM parsers are non-trivial; encapsulated transfer syntaxes, JPEG 2000 streams, and multi-frame images are notorious sources of bugs.
- **P2 (harm given hazard):** **3 Occasional** — many corrupted images are obviously corrupt and rejected by the clinician.
- **P (pre-control) = P1 × P2 ≈ Occasional / 3.**
- **Risk evaluation (pre-control):** S=3, P=3 → **A** (already in the acceptable zone, but at the edge — controls are still mandatory to keep the residual well inside A).
- **Risk-control measures:**
  1. **Technical** — DICOM parser unit tests with conformance vectors (current 83-test suite includes pixel-parser tests; gap: add encapsulated-transfer-syntax fuzz tests). Maps to UCF **SDLC-006** (coverage gate) and **FUZZ-001**.
  2. **Technical** — Reject encapsulated / compressed pixel data with `InvalidDicomFormat` rather than guessing pixel layout (already implemented in `medimg.rs`).
  3. **Technical** — Hash imaging output and log to audit trail; corrupted output is post-hoc detectable. Maps to UCF **LOG-001**.
  4. **Technical** — Class C process rigor on `medimg.rs` and `dicom.rs` per IEC 62304 §5.5/§5.6 (unit + integration testing with traceability).
  5. **Organizational** — Pre-release clinical-workflow validation on representative real studies before any imaging-pipeline change ships.
  6. **Information for safety** — Labeling: NexusAI OS is an **adjunct** to the clinician's professional judgment; clinicians are instructed to verify unexpected findings against the original study or a second tool.
- **Residual risk:** S=3, P (post-control) ≈ **2 Remote** (defects that survive Class C process + clinical validation are rare). Cell **A**. **Acceptable.**
- **Benefit-risk analysis:** Not required (residual is acceptable).
- **Verification:** `cargo test-host` (DICOM parser tests); pre-release clinical validation (organizational SOP).

---

### 5.2 H-02 — Unauthorized PHI access

- **Hazardous situation:** An unauthorized party (external attacker, malicious insider, departing employee) obtains PHI from the device or in transit.
- **Sequence of events:**
  1. Attacker gains a foothold via stolen credential, compromised service account, network MITM, or physical access.
  2. RBAC / TLS / encryption-at-rest fails to prevent or detect access.
  3. PHI is exfiltrated.
  4. Insurance fraud, employment discrimination, blackmail; or — in the worst case — pollution of the patient's record with attacker-introduced data leading to incorrect treatment decisions downstream.
- **Severity:** **3 Serious** in the downstream-care-pollution scenario; **2 Minor** in the privacy-only scenario. Worst-case used: **3**.
- **Probability — pre-control (P1):** Without controls, attackers exploiting weak access controls are **Probable** (4) in the broader healthcare industry.
- **P2:** **2 Remote** — most attacks are detected before record-pollution occurs and corrected.
- **P (pre-control) ≈ Occasional / 3.**
- **Risk evaluation (pre-control):** S=3, P=3 → **A** (edge of acceptable; controls mandatory).
- **Risk-control measures:**
  1. Encryption at rest — EFS2 encrypts data extents with a length-preserving ChaCha20 XOR keystream (`src/kernel/fs.rs:85-95`): confidentiality only, no per-sector integrity tag, keystream reused on in-place rewrite (UCF **DP-001** partial). *(2026-11-26: on-disk format v5, in use from 2026-08-31, also reused keystream across neighbouring METADATA sectors, so file names, record headers and inline small files (≤ 3993 B) were recoverable from the card without the key. Format v6 (`src/kernel/efs2_siv.rs`, per-write synthetic IV) fixes it; v5 volumes are migrated in place on first mount, power-cut safe — except on an OTA probation boot, where the volume stays v5 (and keeps the v5 leak for writes made then) until the first boot after the slot is confirmed, so a rollback to a pre-c5acdf3f kernel never meets a volume it would format (R1); and the card's old metadata ciphertext and padding are overwritten by the migration and, since 2026-11-27, by every format (the format paths used to leave the old log, readable without the key). A card image taken before the migration, a card last written by an older kernel, and sectors retained by flash wear levelling still disclose names and inline files as of that time; the data-extent rewrite reuse stays open. **This measure does not reduce the risk against a person who holds the card on `provisioned-hmac` images (every Orange Pi 5B image): the root seed is compiled into the kernel image on the same card, so the card yields both EFS2 keys and v6 protects nothing against them; one build host's seed is shared by every board it flashes (C-1, 2026-11-27; release blocker in `docs/PRODUCTION_READINESS.md`, fix = seed off the medium). v6 fixes the KEYLESS metadata leak only. R1 residual: The first-stage skeleton boots slot A on ANY failure to read the boot-control block, so on a device whose active slot is B a single storage glitch can run the other slot's kernel; no failed OTA is needed. The rollout rule (never-format release at or after c5acdf3f in BOTH slots, or confirmed in both) is a release gate (`docs/development/releases.md`). The kernel's migration gate defers on any boot whose running slot is not the BCB's active slot, and on any boot it knows to be a trial, but it cannot see the other slot's build.)* AES-256-GCM (`src/kernel/crypto.rs`, UCF **CR-001** partial) protects application payloads (medimg, webhook, cloud objects) only. *(2026-09-29: weaker than originally credited; residual below pending COMPLY re-evaluation.)*
  2. TLS 1.3 in transit (`src/kernel/tls*.rs`, `https*.rs`, `webhook.rs`) — UCF **CR-002**.
  3. RBAC (`src/kernel/rbac.rs`) with least-privilege role definitions; ManageWebhooks removed from Clinician role per Group F fix — UCF **AC-001**.
  4. PBKDF2 ≥ 600 000 iterations + per-credential salt — UCF **CR-004**.
  5. HIPAA audit log on every PHI access (`src/kernel/audit.rs`) — UCF **LOG-001**.
  6. Path-traversal protection in FS FFI (Group I fix) — UCF **SBX-001**.
  7. Webhook URL injection protection (CR/LF/NUL rejected; non-empty hostname required) — UCF **NET-001**.
  8. SecureVault implements `Zeroize + Drop` so key material is zeroed on drop — UCF **CR-007**.
  9. Information for safety: customer is contractually obliged (BAA) to operate the device on a network they control; physical-access controls are the customer's responsibility.
- **Residual risk:** S=3, P (post-control) ≈ **1 Improbable** for record-pollution; **2 Remote** for privacy-only. Cell **A**. **Acceptable.**
- **Benefit-risk analysis:** Not required.
- **Verification:** Crypto unit tests (`cargo test-host`); penetration-test plan (planned, SP-2); HIPAA audit-log review on every release.

---

### 5.3 H-03 — Loss of availability during clinical workflow

- **Hazardous situation:** The OS hangs, kernel-panics, or otherwise becomes unresponsive while the clinician is actively using the device in a procedure.
- **Sequence of events:**
  1. Clinician depends on the device for an in-progress workflow (intra-procedure imaging, real-time monitoring, lookup of allergy/med list).
  2. The OS becomes unresponsive due to a defect (deadlock, OOM, panic), a denial-of-service attack, or a flaky peripheral.
  3. The procedure is delayed while the device is restarted or a fallback is procured.
  4. Patient is held under sedation / anesthesia longer than planned, or the procedure is aborted and rescheduled.
- **Severity:** **3 Serious** — anesthesia / sedation extension is a recognized clinical adverse event; aborted procedure may necessitate re-scheduling and a second induction.
- **Probability — pre-control (P1):** Without controls, complex bare-metal kernels exhibit **Occasional** crashes (3).
- **P2:** **2 Remote** — most clinical workflows have a fallback (paper, alternate workstation).
- **P (pre-control) ≈ Remote / 2.**
- **Risk evaluation (pre-control):** S=3, P=2 → **A**.
- **Risk-control measures:**
  1. Class C process rigor (IEC 62304 §5.5/§5.6) — UCF **SDLC-006**, **SLM-001**, **CLASS-001**. *Partial: the coverage gate sees only host-mounted modules and SLM-001 is a gap.*
  2. **Implemented 2026-09-29, board verification pending:** the watchdog is armed at boot and the panic / fatal-trap path persists a reset reason and resets into a known state or an explicit safe hold — UCF **AVL-001** (partial: QEMU-verified with `make test-fault-response` / `make test-fault-seed-gate`; the RK3588 watchdog and reset path await the FAULT board batch). Before that date no watchdog was armed and the panic handler spun forever.
  3. **Implemented 2026-09-29, board verification pending:** a persisted crash record (reset reason and fault context surviving the reset), read back after boot — UCF **AVL-001**, **LOG-001** partial.
  4. Memory-safety properties of Rust eliminate whole classes of OS-crash root causes (use-after-free, buffer overflows).
  5. DoS-resistance: bounded resource allocation; rate-limited inputs on network paths; half-open TCP slots expire and the listeners are serviced while a GUI window is focused, Python runs or the LLM decodes (SVC workstream, 2026-09-29; board verification pending).
  6. Information for safety: labeling specifies that NexusAI OS is one of multiple workflow tools and the customer must maintain a documented fallback (paper or secondary workstation).
- **Residual risk (re-evaluated 2026-09-29):** measures 2, 3 and 5 exist but are verified only under QEMU, so no reduction is credited yet: S=3, P (post-control) = **2 Remote** — a hang is Occasional (P1 = 3) until the watchdog is verified on the target, and P2 is Remote only because of the customer fallback in measure 6. Cell **A** under §3.3, but acceptability currently rests on information for safety instead of a verified protective measure, contrary to the priority order of ISO 14971:2019 §7.1. **H-03 stays open** until the AVL-001 watchdog and reset-reason controls are verified on the Orange Pi 5B.
- **Benefit-risk analysis:** Not required while the cell is A; revisit with the re-evaluation.
- **Verification:** QEMU fault-response and service-pump regressions (`make test-fault-response`, `make test-svc-cli`); release-gate soak on the target board (planned, SOAK workstream). No board evidence exists yet.

---

### 5.4 H-04 — Software update introduces clinical regression

- **Hazardous situation:** A new version of NexusAI OS is deployed; the new version has a defect that affects clinical computation (default windowing changed, measurement-unit conversion bug, FHIR/HL7 field mapping changed).
- **Sequence of events:**
  1. Update is rolled out via the customer's own update process.
  2. New defect is present in deployed fleet.
  3. Clinician interprets data computed by the new defect as if it were correct; takes clinical action.
  4. Misdiagnosis or wrong treatment.
- **Severity:** **3 Serious**.
- **Probability — pre-control (P1):** **Occasional** (3) — defects do appear in releases.
- **P2:** **3 Occasional** — many regressions are caught quickly by clinicians who notice "this looks different from yesterday."
- **P (pre-control) ≈ Occasional / 3.**
- **Risk evaluation (pre-control):** S=3, P=3 → **A** (edge; controls mandatory).
- **Risk-control measures:**
  1. Change-control SOP (planned, SP-5) — every change to clinical-relevant code (Class B/C) requires regression-test pass + clinical reviewer sign-off — UCF **SDLC-002**.
  2. Pre-release validation on canonical clinical studies — no UCF control yet (COMPLY workstream).
  3. Stage rollout: customers can pin a specific version; rollouts can be canaried.
  4. Anomaly logging (`ANOMALY_LOG.md`) so an emerging field issue surfaces fast — UCF **PMS-001**.
  5. Post-market surveillance feedback loop (`POST_MARKET_SURVEILLANCE.md`) — UCF **PMS-001**.
  6. Code-signed releases; rollback path published with each release.
- **Residual risk:** S=3, P (post-control) ≈ **2 Remote**. Cell **A**. **Acceptable.**
- **Benefit-risk analysis:** Not required.
- **Verification:** Change-control gate; regression-suite execution on every release.

---

### 5.5 H-05 — Sandbox escape → arbitrary kernel control

- **Hazardous situation:** Customer-installed Python plugin (or compromised bundled plugin) executes attacker code that escapes the MicroPython runtime and gains kernel privilege.
- **Sequence of events:**
  1. Plugin is loaded into the MicroPython runtime.
  2. Plugin exploits a defect in the FFI surface (`micropython_port/edgeos_mp.c`, `src/kernel/python.rs`) to call into the kernel with attacker-controlled arguments.
  3. Attacker reads, modifies, or fabricates clinical data; or destabilizes the system; or installs persistence.
  4. Down-stream harm = misdiagnosis (H-01), unauthorized access (H-02), or denial of care (H-03).
- **Severity:** **3 Serious** (cascade into other hazards).
- **Probability — pre-control (P1):** Without sandbox isolation, the FFI surface is the primary attack surface — **Probable** (4) in the absence of strict input validation.
- **P2:** **3 Occasional** — many escape attempts are detected.
- **P (pre-control) ≈ Probable / 4.**
- **Risk evaluation (pre-control):** S=3, P=4 → **NA** — controls are mandatory.
- **Risk-control measures:**
  1. Strict input validation on every FFI entry point in `python.rs`: bounded byte-length scans (Group G fix), safe `from_utf8` (no `from_utf8_unchecked`), pointer-return for encrypted blobs to avoid 1 KB truncation.
  2. Path-traversal check in FS FFI (Group I fix).
  3. Audit log on every FFI call that touches a sensitive resource (`AUDIT_LOG`).
  4. Plugin signing via the signed sandbox manifest (installer exists, no caller yet) — UCF **SBX-001**.
  5. **Future:** Sandbox isolation (SBX-001 in SP-2) with MMU-enforced address-space separation between plugin and kernel — eliminates the entire attack surface.
  6. Information for safety: customer is contractually obliged to install only signed plugins.
- **Residual risk pre-SBX-001:** S=3, P ≈ **2 Remote**. Cell **A**. Acceptable but at edge — SBX-001 is tracked as a high-priority hardening item.
- **Residual risk post-SBX-001 (target):** S=3, P ≈ **1 Improbable**. Cell **A**. Acceptable with margin.
- **Benefit-risk analysis:** Not required.
- **Verification:** FFI fuzz tests (planned); penetration test on FFI surface (planned, SP-2); SBX-001 integration test once implemented.

---

### 5.6 H-06 — Audit-log tampering hides safety-relevant events

- **Hazardous situation:** A safety-relevant anomaly occurs; the audit log is tampered with (truncated, edited, deleted) so post-incident root-cause analysis cannot identify the cause.
- **Sequence of events:**
  1. Anomaly that causes patient harm or near-miss occurs.
  2. Adversary (or a software defect) alters the audit log to remove or distort the relevant entries.
  3. Investigation cannot identify the root cause.
  4. Same defect / attack repeats — repeated harm; regulatory action when discovered.
- **Severity:** **3 Serious** (regulatory action; repeated patient harm).
- **Probability — pre-control (P1):** **Remote** (2).
- **P2:** **2 Remote**.
- **P (pre-control) ≈ Remote / 2.**
- **Risk evaluation (pre-control):** S=3, P=2 → **A**.
- **Risk-control measures:**
  1. Audit log uses CRC-32 `data_hash` per entry; entries are append-only; integrity check on read — UCF **LOG-001**.
  2. **Future:** Hash-chain audit log with per-entry HMAC over previous entry's hash (planned, SP-3) — makes silent truncation detectable.
  3. Audit-log shipping to an external collector (planned, SP-3) so on-device tampering is moot — UCF **LOG-003** (offsite shipping not implemented).
  4. RBAC restricts audit-log access to the audit role only.
  5. Resource-name whitelist (13 named resources, Group I fix) prevents arbitrary log entries from polluting the trail.
- **Residual risk:** S=3, P (post-control) ≈ **1 Improbable**. Cell **A**. **Acceptable.**
- **Benefit-risk analysis:** Not required.
- **Verification:** Audit-log unit tests; hash-chain integration test (when implemented).

---

### 5.7 H-07 — Adversarial ML on imaging analysis

- **Hazardous situation:** When ML-based imaging analysis is enabled (advisory feature), an adversarially-crafted image (or a benign image with rare pathological pattern) misleads the model into a wrong classification or segmentation.
- **Sequence of events:**
  1. Image is loaded into NexusAI OS.
  2. ML model produces a classification / segmentation suggestion that is wrong.
  3. Clinician — under time pressure — accepts the suggestion without independent verification.
  4. Misdiagnosis.
- **Severity:** **3 Serious**.
- **Probability — pre-control (P1):** **Probable** (4) for adversarial inputs (in research literature); **Occasional** (3) for benign-but-rare patterns.
- **P2:** **2 Remote** — clinicians are trained to verify ML suggestions.
- **P (pre-control) ≈ Occasional / 3.**
- **Risk evaluation (pre-control):** S=3, P=3 → **A** (edge).
- **Risk-control measures:**
  1. ML output is **advisory only**; the device labels every ML-derived suggestion with a clear "AI suggestion — clinician verification required" badge.
  2. Confidence threshold: low-confidence outputs are not surfaced.
  3. Adversarial-input detection (planned, SP-3): out-of-distribution detector that flags unusual inputs.
  4. Periodic re-training data review; published model card.
  5. ML pipeline classified Class B (per `IEC62304_SOFTWARE_CLASSIFICATION.md` row 21) — full IEC 62304 §5 process.
  6. Information for safety: labeling explicitly states AI is an adjunct; clinician retains diagnostic authority.
- **Residual risk:** S=3, P (post-control) ≈ **2 Remote**. Cell **A**. **Acceptable.**
- **Benefit-risk analysis:** Not required at residual; benefit (faster triage, second-reader effect) substantially outweighs residual risk.
- **Verification:** Model-card review; OOD-detector test (when implemented); clinical validation on canonical adversarial test set.

---

### 5.8 H-08 — Unpatched CVE in deployed fleet

- **Hazardous situation:** A known vulnerability (CVE) exists in a SOUP component (or in NexusAI OS itself) and is unpatched in the deployed fleet for an extended window because the update process is slow or opt-in.
- **Sequence of events:**
  1. CVE is published in a SOUP component or NexusAI OS itself.
  2. Patch is available, but customer has not yet applied it.
  3. Attacker exploits the CVE during a clinical workflow.
  4. Cascade into H-02 (PHI access), H-03 (denial of care), or H-05 (sandbox escape).
- **Severity:** **3 Serious** (cascade).
- **Probability — pre-control (P1):** **Occasional** (3) — published exploits are common.
- **P2:** **3 Occasional**.
- **P (pre-control) ≈ Occasional / 3.**
- **Risk evaluation (pre-control):** S=3, P=3 → **A** (edge).
- **Risk-control measures:**
  1. Vulnerability-disclosure program (`VULN_DISCLOSURE.md`) — UCF **VDP-001**.
  2. Continuous SCA / dependency scanning on every CI run (cargo-audit + cargo-deny, implemented) — UCF **SDLC-004**.
  3. SBOM published with each release (Cargo-only; non-Rust SOUP missing) — UCF **SDLC-003**, **SOUP-001**.
  4. Anomaly-log + post-market surveillance loop (`ANOMALY_LOG.md`, `POST_MARKET_SURVEILLANCE.md`) — UCF **PMS-001**.
  5. Hot-fix release channel with documented SLA: critical CVE → patch within **30 days** of disclosure (proposed; to be ratified in SOP).
  6. Information for safety: SOP for customers on rapid patch application.
- **Residual risk:** S=3, P (post-control) ≈ **2 Remote**. Cell **A**. **Acceptable.**
- **Benefit-risk analysis:** Not required.
- **Verification:** SCA tool integrated in CI; quarterly CVE-response drill.

---

### 5.9 H-09 … H-15 — Identified 2026-09-29, risk evaluation pending

These hazards were identified from `docs/OS_GAP_REVIEW_2026-09-29.md`. Probability, risk-control measures and residual risk are **not yet evaluated**; the COMPLY workstream re-runs hazard analysis for the listener and agent release. Residual-risk acceptance (§7) cannot be granted while any of them is open. TIME-001 (H-10) and the SVC service pump (H-12) landed on 2026-09-29 and are inputs to that evaluation, not a substitute for it.

| Hazard | Source findings | Provisional severity (worst credible) | Evaluation owner |
|---|---|---|---|
| H-09 Clinical message acknowledged but not processed | medical-protocols-compliance-03 | 3 Serious | COMPLY + MED |
| H-10 Clinical and audit records carry wrong time | platform-boot-time-power-01/03, medical-protocols-compliance-01/02 | 3 Serious | COMPLY + TIME |
| H-11 Stored clinical data or audit trail lost | storage-fs-ota-09, reliability-resilience-v01 | 3 Serious | COMPLY + EFS2 |
| H-12 Clinical services unavailable during normal UI use | reliability-resilience-05, core-kernel-02 | 3 Serious | COMPLY + SVC |
| H-13 Device measurement values received but not recorded | medical-protocols-compliance-07 | 3 Serious | COMPLY + MED |
| H-14 Undetected modification of stored images or data | medical-protocols-compliance-v01, storage-fs-ota-v02 | 3 Serious | COMPLY + EFS2 |
| H-15 Agent-generated actions change device state without human confirmation | agent-control-plane-01/05/10/20, python-runtime-gui-03 | 4 Critical (cascade) | COMPLY + AGENT |

---

### 5.10 H-16 — AI detection overlay misleads the operator

Added 2026-12-10 with real-time detection M1 (`detect`, `src/kernel/det_svc.rs`, `det_pipeline.rs`). **Evaluation is provisional: clinical acceptability is NOT signed off, nothing here is board-verified, and no claim of safety or certification is made.**

- **Hazardous situations (each a separate failure mode):**
  1. *Missed detection* - a finding is on screen but no box or mask is drawn.
  2. *False detection* - a box or mask marks something that is not there.
  3. *Stale or mismatched overlay* - boxes or mask belong to an earlier frame, or the mask and boxes come from different frames.
  4. *Generated text taken as a clinical finding* - the `txt` layer caption is read as a diagnosis.
  5. *AI silently stopped* - the detector stalls or is off and the operator assumes "no boxes" means "nothing found".
  6. *Overlay hides the picture* - boxes, mask or text cover the finding.
  7. *Frozen picture* (live pane, 2026-12-10) - the picture in the live video pane stops while the window looks normal.
  8. *Delay unnoticed* - the picture shown lags the real scene (analysis path, copy, display) and the operator does not know.
  9. *Picture and boxes from different frames* - boxes drawn over a picture they were not computed on.
  10. *Path A overlay hides GUI elements* - the hardware overlay plane sits above the whole GUI plane and can hide an alarm, dialog or toast drawn into the pane's rectangle.
- **Severity (provisional):** **3 Serious** (worst credible: the overlay is an aid to a human, not the sole basis of a decision).
- **Risk-control measures (as built):**
  1. Age-based display: a result older than 2 frame periods is drawn dashed; older than 500 ms it is removed. A mask lagging the boxes on `src=detect` is tagged "mask N ms earlier". No other age is printed on the overlay.
  2. State banners: `AI PAUSED` (detector stalled), `AI OFF`, `AI STATE UNKNOWN`, `NO PICTURE`; the video continues underneath.
  3. Same-frame pairing: with `src=detect`, boxes and mask are taken from one published result and one frame number.
  4. Text layer: on screen only under the heading "Generated text" ("unknown" when the text is not fresh); its frame number and age are shown only by the console `detect caption`; never written to any log; latched off when over its time budget so it cannot delay detection or video.
  5. Operator decides: the overlay never triggers an action; `detect on|off|bench` are local-console and operator-only; `on` and `off` are audited (`detect/on`, `detect/off`) and a refusal of any verb is audited (`detect/<verb>`, Denied); remote and agent origin are refused.
  6. Overlay opacity is a setting (`mask=<0..0.8>`) and the layers are individually switchable.
  7. Live pane (`src=live`, `live_pane_svc.rs`, QEMU-tested, board-pending): the picture is the analysed frame itself and its boxes/mask come from the same sequence number (control for mode 9). With no new frame the picture is removed at 500 ms under `NO SIGNAL` / `AI PAUSED` (control for mode 7). While AI is on and a picture is shown, a warning bar reads `AI ON - PICTURE DELAYED <lag> ms` (amber, red above 100 ms) and the tag `AI <fps> fps <lag> ms` sits in the bar (control for mode 8; the delay itself is accepted by the owner, the warning is the control). `fit=cover` is ignored on live panes so boxes and mask stay on their pixels.
  8. Path A (hardware overlay) is opt-in (`monitor video overlay on`, default `fb-cpu`) and fail-closed: allowed only on positive evidence (one native-drawn NXUI window, no screensaver or demo stream, destination validated), any GUI-plane write from another writer (`vga::gui_plane_writes`) hides it, and a flip not latched within 3 pairs / 100 ms ends in `overlay=stuck` for the pane's life (control for mode 10). Known consequence: a software pointer or any background writer keeps path A off.
- **Scoring of the live-pane modes (7-10):** owner-pending. Severity, probability and residual are NOT re-assessed here and no sign-off is implied.
- **DRAFT scoring (2026-12-10) - PROPOSED BY AN AI ASSISTANT, NOT APPROVED.** Written at the owner's request as a starting point for a qualified reviewer (clinical / regulatory). It is NOT a risk evaluation, NOT an acceptance and changes nothing above: H-16 stays **not accepted**. Scales and matrix from §3 (S = severity 1-5, P = probability 1-5, cell from §3.3). "P after" assumes the listed controls work as designed; none is board-verified.

  | # | Failure mode | S | P before | P after (draft) | Cell after | Reasoning (draft) | Holds only if |
  |:-:|---|:-:|:-:|:-:|:-:|---|---|
  | 1 | Missed detection | 3 | 4 | 3 | A (edge) | No control lowers model misses; P2 is lowered because the clinician reads the picture, the overlay is an aid. | Sensitivity measured on a validated dataset; labeling says "no box does not mean nothing there"; operator training. |
  | 2 | False detection | 2 | 4 | 3 | A | Harm is usually an extra look or extra test; operator decides, overlay triggers nothing. | Specificity measured; labeling. |
  | 3 | Stale / mismatched overlay | 3 | 3 | 2 | A | Age dashing, removal at 500 ms, same-frame pairing (controls 1, 3). | G1 timing table confirms ages on the board. |
  | 4 | Generated text taken as finding | 3 | 3 | 2 | A | "Generated text" heading; no caption model ships today (test stub only). | Re-score when a real caption model is added. |
  | 5 | AI silently stopped | 3 | 3 | 2 | A | Banners AI PAUSED / AI OFF / AI STATE UNKNOWN (control 2). | Usability check that banners are noticed. |
  | 6 | Overlay hides the picture | 3 | 3 | 2 | A | Opacity setting, layers switchable (control 6). | Usability check. |
  | 7 | Frozen picture | 3 | 3 | 1 | A | Picture removed at 500 ms under NO SIGNAL / AI PAUSED (control 7). | Board Step 7 stall check passes. |
  | 8 | Delay unnoticed | 3 | 4 | 2 | A | Delay is accepted by the owner and always announced by the warning bar, red above 100 ms (control 7). | Board Step 7 bar-vs-photo lag check; labeling that the picture is delayed while AI is on; usability check that the bar is read. |
  | 9 | Picture and boxes from different frames | 3 | 3 | 1 | A | Structural: both come from one sequence number (control 7). | Board Step 7 pairing check. |
  | 10 | Path A overlay hides an alarm / dialog | 4 | 3 | 2 | A | Opt-in, off by default, fail-closed on any other GUI-plane writer, stuck flips bounded (control 8). S=4 because a hidden alarm may be critical. | Board Step 7 "dialog/alarm not hidden" and "foreign writer keeps overlay off" pass; until then keep path A off in any clinical use. |

  **Additional scenarios (DRAFT, same status as above).** Failure modes not in the hazardous-situation list, added at the owner's request so the review covers the whole use, not only the overlay drawing. "Existing control" names only what the code has today; "none" means a gap.

  | # | Scenario | S | P before | P after (draft) | Cell after | Existing control | Gap / holds only if |
  |:-:|---|:-:|:-:|:-:|:-:|---|---|
  | 11 | Wrong model file loaded (wrong version, wrong organ, test model) | 3 | 3 | 3 | A (edge) | `detect on model=<path>` is operator-only; the model's sha256 prefix is printed and audited. | No signature or approved-model list is checked. Needs a signed model manifest stating intended use. |
  | 12 | Model file tampered with (targeted misses) | 4 | 2 | 2 | A (edge) | sha256 audited after the fact; physical access out of scope (SECURITY.md). | No signature check before use; NA if P rises to 3. Needs signed models. |
  | 13 | Class names mapped wrongly (box labelled with the wrong finding) | 3 | 3 | 3 | A (edge) | `classes=` set by the screen author. | No check that labels match the model's classes. Needs labels carried inside the signed model. |
  | 14 | Score threshold set too high or a class hidden (fewer boxes, looks like "nothing found") | 3 | 3 | 3 | A (edge) | `score=` and `classes=:min` are operator settings. | Active threshold is not shown on the pane. Show it, or lock it per approved model. |
  | 15 | Input outside the model's training domain (smoke, blood, blur, low light, other device's colours) - quietly worse results | 3 | 4 | 4 | **NA** | None. | Intended-use limits in the labeling; image-quality warning; validation across devices. **Not acceptable as drafted.** |
  | 16 | Boxes drawn in the wrong place (scaling, letterbox, rotation, resolution change mid-stream) | 3 | 3 | 2 | A | One mapping function for boxes; `fit=cover` ignored on live panes; withdrawn on NO SIGNAL. | Board Step 7 placement check at each resolution and after an HDMI mode change. |
  | 17 | Colour shown wrong (RGB/BGR swap, wrong range) changes how tissue looks | 3 | 2 | 2 | A | Fixed RGB888 path for HDMI-RX; camera conversion in one place. | Board colour-chart check on each source. |
  | 18 | Two cameras: pane shows a different camera than the operator thinks | 3 | 3 | 3 | A (edge) | `source=` named in `detect status`. | Source name not shown on the pane. Show it. |
  | 19 | Demo / synthetic / test-pattern source mistaken for the live patient | 4 | 2 | 1 | A | Demo stream tag always ends in `DEMO`; synthetic sources are named. | Board check that every synthetic source is labelled on screen. |
  | 20 | Detection load slows the rest of the device (vitals, alarms, console) | 4 | 3 | 3 | **NA** | Text layer latches off over budget; pump uses try_lock. | Detection still runs on core 0 with the main loop; no measured effect on alarm timing. Needs board measurement or moving detection off core 0. **Not acceptable as drafted.** |
  | 21 | Out of memory or crash during a procedure (picture lost) | 3 | 2 | 2 | A | Buffers reserved with try_reserve, NO PICTURE banner on failure, watchdog reset. | Soak test on the board (hours, both sources). |
  | 22 | Device reboots mid-procedure (watchdog, power) | 3 | 2 | 2 | A | Watchdog; detection is off after boot until the operator starts it. | Labeling: the scope's own monitor stays the primary view. |
  | 23 | Screenshot or recording with boxes burned in used later as the clinical source image | 3 | 3 | 2 | A | Screen captures flagged composite; `rec source` keeps camera frames unmodified with a separate overlay track. | Training; export names that say "composite". |
  | 24 | Automation bias / deskilling over time (clinician looks less carefully) | 3 | 4 | 3 | A (edge) | "Aid only" wording; operator decides. | Labeling, training, usability study. |
  | 25 | Many false boxes distract the clinician during a critical step | 3 | 3 | 3 | A (edge) | Layers switchable, opacity setting. | One-key AI off on the pane; usability study. |
  | 26 | Lag computed wrong (clock jump) so the warning bar says less than real | 3 | 2 | 1 | A | Lag uses the monotonic counter, not wall time; overlay lag counts the oldest picture on screen. | Board photo-clock check (G1 step 2.6). |
  | 27 | Patient images leave the device through logs or the interaction log | 2 | 2 | 1 | A | No picture or caption text written to any log; interaction log holds metadata only. | Covered by privacy risks; re-check when level-3 text capture is enabled. |

  **Draft view on the additional scenarios:** 15 (input outside training domain) and 20 (detection slowing alarms and vitals) are **not acceptable** in this draft and need new controls, not only verification. 11-14 depend on a signed model with its own labels and intended use, which does not exist yet.

  **Draft overall view:** with every "Holds only if" condition met, all ten modes would fall in the A zone of §3.3, modes 1 and 10 nearest the edge. Today none of those conditions is met (no validated dataset, board gates not run, no labeling or training), so the draft recommends **keeping H-16 not accepted** and leaving path A off. A qualified reviewer must check, change and sign these numbers before they mean anything.
- **Not controlled yet:** detector sensitivity and specificity (no validated dataset, no sample model bundled); true latency and frame-drop behaviour on the board (gate G1 timing table is empty); operator training and labeling text; usability evaluation of banner and dashing visibility.
- **Residual risk:** not accepted. Author's estimate S=3, P (post-control) ≈ 2-3, i.e. in or near the edge cell, pending the items above. Residual-risk acceptance (§7) cannot be granted while this hazard is open.
- **Verification:** host tests (`det_tests`), QEMU `make test-detect`; board gate `docs/evidence/board/2026-12-09-detect-m1-g1.md` (timing table, `detect bench`, `detect status`; Step 7 for the live pane). Spec `docs/superpowers/specs/2026-12-10-live-video-pane-design.md`.



### 5.11 H-17 — Voice interface (DRAFT, 2026-12-10)

**DRAFT - PROPOSED BY AN AI ASSISTANT, NOT APPROVED, NOT ACCEPTED.** Added at the owner's request. Covers speech-to-text (`listen`, whisper-tiny.en, `stt_*.rs`), text-to-speech (`say`, `tts_*.rs`) and speech-to-speech (`audio.listen` / `audio.say` / `audio.talk` / `audio.converse`). Board-untested; the 5B microphone capture is not built. Scales and matrix from §3.

| # | Scenario | S | P before | P after (draft) | Cell after | Existing control | Gap / holds only if |
|:-:|---|:-:|:-:|:-:|:-:|---|---|
| V1 | Mis-transcription of a drug, dose, number, side or name ("fifteen" / "fifty", "left" / "right") | 4 | 4 | 3 | **NA** | None specific; transcript shown as text. | Read-back and confirm before any use; numbers and sides never taken from voice alone. **Not acceptable as drafted.** |
| V2 | Non-English speech, accents, masks, noise or alarms in the room degrade the transcript silently | 3 | 4 | 4 | **NA** | Model is English-only (whisper-tiny.en). | Labeling of supported language and conditions; confidence or noise warning. **Not acceptable as drafted.** |
| V3 | Model invents words in silence or noise (hallucinated transcript) | 3 | 3 | 2 | A | `repeat_guard` stops silence loops; first 30 s only. | Test set with silence and room noise. |
| V4 | Speech from another person (patient, visitor, TV) taken as the operator's command | 3 | 3 | 3 | A (edge) | Voice does not run console commands by itself today. | Keep voice out of the command path, or speaker check plus confirmation. |
| V5 | Text-to-speech says a value wrong or unclear (units, decimals) | 3 | 3 | 2 | A | Same text shown on screen. | Units spelled out; screen stays the reference. |
| V6 | Spoken answer heard by people who should not hear it (PHI aloud) | 2 | 4 | 3 | A | Operator chooses to play audio. | Labeling; volume / headset guidance. |
| V7 | Recording of the room kept or sent off the device | 2 | 3 | 1 | A | Endpointed turns are RAM-only; transcripts never audited; remote model refused unless `allow_remote=True`. | Re-check if recording to file is added. |
| V8 | Voice path slow or stuck during a procedure (CPU-heavy inference) | 3 | 3 | 2 | A | Ctrl-C; runs in the foreground only when asked. | Board timing; must not starve vitals and alarms (see H-16 #20). |
| V9 | Voice answer comes from the language model and is wrong (see H-18) | 4 | 3 | 3 | **NA** | Inherits H-18 controls. | Same as H-18. |

**Draft view:** V1, V2 and V9 are not acceptable as drafted; voice should stay a convenience for non-clinical use until read-back, language limits and H-18 are settled.

### 5.12 H-18 — Conversational and ambient AI (DRAFT, 2026-12-10)

**DRAFT - PROPOSED BY AN AI ASSISTANT, NOT APPROVED, NOT ACCEPTED.** Added at the owner's request. Covers the on-device language models (console chat, Qwen primary / planner / coder slots, MoE), remote models (`llm_remote`), retrieval (`rag.rs`), memory (`memory_agent.rs`), generated scripts and GUIs, and any "ambient" use (AI listening, summarising or suggesting in the background). Continuous ambient listening or note-taking is **not built**; rows marked (if built) score it ahead of time. Agent actions are H-15.

| # | Scenario | S | P before | P after (draft) | Cell after | Existing control | Gap / holds only if |
|:-:|---|:-:|:-:|:-:|:-:|---|---|
| A1 | Wrong or made-up clinical answer believed (dose, interaction, guideline) | 4 | 4 | 3 | **NA** | LOW CONFIDENCE warning (`answer_policy`, thresholds uncalibrated); did-you-mean held for y/n. | Labeling "not a clinical source"; block or refuse dosing questions; calibrated thresholds. **Not acceptable as drafted.** |
| A2 | Outdated knowledge (model trained before current guidelines) | 3 | 4 | 4 | **NA** | None. | Show model date; retrieval from an approved, dated source only. **Not acceptable as drafted.** |
| A3 | Retrieval (RAG) or memory returns another patient's data or an old note | 4 | 3 | 3 | **NA** | None specific found. | Patient scoping of memory and retrieval; show the source of each fact. **Not acceptable as drafted.** |
| A4 | Prompt injection through a document, message or file the AI reads, leading to a harmful answer or action | 4 | 3 | 2 | A (edge) | Agent policies only tighten, needs-approval prompts, agent origin refused on safety verbs (H-15). | Red-team test set; content from outside always marked as data. |
| A5 | PHI sent to a remote model provider | 3 | 3 | 2 | A | Remote model is opt-in with an operator key; `audio.talk` refuses remote unless allowed; interaction log records each call. | BA agreement with the provider; default deny remote in HIPAA mode. |
| A6 | Level-3 interaction text capture sends conversation content to the vendor | 3 | 2 | 2 | A | Off unless set by Admin; sealed to the vendor key; audited config change. | BA question before switching on. |
| A7 | Generated script or GUI behaves wrongly in a clinical screen | 4 | 3 | 2 | A (edge) | Template-first rendering; validated NXUI; medical widgets drawn in fixed font; scripts sandboxed. | Generated screens never used for clinical values without review. |
| A8 | AI answer slow or device busy (decode on the same cores) while clinical services are needed | 3 | 3 | 2 | A | Service pump runs listeners during decode (H-12); Ctrl-C. | Board measurement with alarms running. |
| A9 | Automation bias: staff trust the assistant over their own judgement | 3 | 4 | 3 | A (edge) | Confidence warning. | Training; usability study. |
| A10 | (if built) Ambient listening records people who did not consent | 3 | 4 | 3 | A (edge) | Not built. | Visible / audible "listening" indicator, consent flow, off by default, RAM-only. |
| A11 | (if built) Ambient summary or note drops or invents a finding and is signed without reading | 4 | 4 | 3 | **NA** | Not built. | Draft-only notes, mandatory review, differences highlighted. **Not acceptable as drafted.** |
| A12 | (if built) Ambient AI acts on overheard speech | 4 | 3 | 1 | A | Not built; agent origin cannot run safety verbs. | Ambient output never triggers actions. |

**Draft view:** A1, A2, A3 and A11 are not acceptable as drafted. Language-model output should be labelled non-clinical and kept out of clinical decisions until those gaps have controls and a qualified reviewer has signed.

### 5.13 H-19 — Sending measurements to an EHR (PROVISIONAL, 2026-12-23)

**PROVISIONAL - PROPOSED BY THE AUTHOR, AN AI ASSISTANT. NOT SIGNED OFF, NOT ACCEPTED.** Added with the approved design of `medical send` (`docs/superpowers/specs/2026-12-23-send-results-to-ehr-design.md`). The function is built and was tested on the host and in QEMU against test servers from this repository, with made-up data and in test mode only; production mode is not tested end to end, and nothing has been used with a real EHR, a real 11073 device or a board.

- **Hazardous situations:** (1) filed under the wrong patient; (2) filed twice without anyone noticing; (3) wrong time or unit; (4) a failed or unconfirmed send believed to have succeeded.
- **Severity (provisional):** **4 Critical** (worst credible: treatment based on a value of another patient). Probability is not evaluated.
- **Risk-control measures (AC-018):**
  1. With the commands a Clinician releases every set; readings are never pre-selected; only `yes` sends. Sends of an app or the agent: H-20.
  2. The patient is confirmed by a system and shown with name and birth date; any ambiguity or disagreement sends nothing.
  3. Readings are offered only when recent, with a trustworthy time, a known code and unit, and a labelled device; values are not converted; a time of receipt is marked as such in the message.
  4. Production mode needs a clinically reviewed code table; HL7 production also needs a patient query server.
  5. A send that may have arrived is shown as `NOT CONFIRMED`; a retry keeps the same IDs; no automatic retry.
- **Residual limits:** an unstamped old reading uploaded late is not detectable; a reading without its own time that the measuring device uploads again looks new and is offered again, also after acceptance or discard and without a restart, so it can be filed twice; after a change to summer time with an old `utc-offset`, a stored reading uploaded about an hour late is sent an hour too late; after a restart the device no longer knows unconfirmed sends or what it sent, so the EHR has to be checked by hand; the reminder about them shows on the local console only; one deceased, unidentified record on the admission list can stop every release; an HL7 receiver that does not drop repeated message IDs can file a retry twice; the clinician can still release for the wrong patient if the check is not read.
- **Open:** review of the code table, probability and residual evaluation, verification of the controls, usability of the confirmation, a hospital trial, sign-off.

### 5.14 H-20 — Medical access for apps and the agent (PROVISIONAL, 2026-12-24)

**PROVISIONAL - PROPOSED BY THE AUTHOR, AN AI ASSISTANT. NOT SIGNED OFF, NOT ACCEPTED.** Added with `docs/superpowers/specs/2026-12-24-app-medical-access-design.md`. Built and tested on the host and in QEMU with test servers from this repository, made-up patients, scripted model replies and sends in test mode only. Not used on a board, with a real EHR or with a real 11073 device; no real model was tested behind `records.ask`.

- **Hazardous situations:** (1) values of another person are filed because the sensor changed its wearer and nobody looked; (2) unchecked values are read as checked ones; (3) an answer from the records concerns another patient, is incomplete or not the newest, and is relied on; (4) a clinician releases without reading the panel.
- **Severity (provisional):** **4 Critical** (worst credible: treatment based on a value of another patient). Probability is not evaluated.
- **Risk-control measures (AC-019, with AC-016 and AC-018):**
  1. Only a signed app, or the agent, that an Admin approved for this right and server. Raw records are a right of their own (`search`), never the agent's; its approval says that they are not checked answers (host-tested, QEMU run pending).
  2. Id, family name and birth date must all fit one record; one patient and one device per send; readings at most 15 minutes old.
  3. A Clinician confirms on the device's own panel. Sending without one is a separate approval whose text says that nobody checks.
  4. Unattended values carry `R` (HL7) or `preliminary` (FHIR) and a fixed note.
  5. The agent takes patient, birth date and device only from what a person typed. A step of a plan always opens the panel, and so does any doubt. A value left out is a doubt, unless the same server already accepted it for the same patient, or it is older than 15 minutes and in no unconfirmed send; those are counted and told (host-tested, QEMU run pending).
  6. A question that is not fully understood is refused; an answer is checked against the records, carries the time of its record and comes with the records and notes. A question about another time, or for the highest or lowest value, gets the records without an answer. "He", "her" and the like must fit the sex on record.
- **Residual limits:** the device cannot know who wears the sensor; whether the EHR shows the mark of an unchecked value is up to the EHR; an app may hide the notes, and with raw records it alone decides what is shown; a script can imitate the sign-in panel; a name that is also a laboratory or ordinary word is not always compared; not every word for another time is known, so only the time in the answer shows that it is of another moment; a line to the agent that is not recognised as one about a patient goes to the normal chat, and an id in a Python variable is not seen; an approved app or agent answers without a sign-in; answers of the agent and the send panel are readable on the serial console.
- **Open:** probability and residual evaluation, verification of the controls, usability of the panel, intended-use and privacy review, a hospital trial, sign-off.

### 5.15 H-21 — Device management: restart and lock (2026-12-26, accepted by the owner 2026-12-27)

**Accepted by Okyaz Eminaga (owner) on 2026-12-27, as described here with its residual limits.** Drafted by an AI assistant. The acceptance is the owner's; it is not a verification on a board, not a probability rating and not the signatures of §7. Added with `docs/superpowers/specs/2026-12-25-nxmdm-2-design.md`. Built and tested on the host and in QEMU. Not used on a board or in a hospital.

- **Hazardous situations:** (1) a device restarts while a patient depends on it, although it looked idle; (2) the console is locked and nobody present can unlock it when it is needed; (3) a profile meant for another device or another moment takes effect.
- **Severity:** **4 Critical** (worst credible: monitoring of a patient is interrupted unnoticed). Probability is not evaluated.
- **Risk-control measures (AC-020):**
  1. A restart by itself only when the device is clearly idle: 10 minutes without input, no app, patient screen, video, recording, session or sensor, no medical client in the last 15 minutes, nothing unconfirmed. What the device cannot read counts as in use. Otherwise a person at its console has to agree.
  2. A 10-second notice before each such restart; any key stops it.
  3. The lock never closes or covers a running app or patient screen; medical listeners, sensors and alarms go on; the startup app still starts after a restart.
  4. An Admin unlocks at the device; a profile unlocks from afar.
  5. A profile with a command or a lock names one device; an independent second person approves it in the service and sees lock and restart marked.
- **Residual limits:** the device cannot know that a patient depends on it; a device without an Admin account or a set clock can only be unlocked by a profile; a profile pushed over SSH has no second person; a locked device with neither keyboard nor serial line has to be switched off and on to start a closed app again.
- **Open:** probability and residual evaluation, verification of the controls on a board, site guidance on when to lock or restart, the signatures of §7.

### 5.16 H-22 — Bluetooth sensors under a signed policy (PROVISIONAL, 2026-12-29)

**PROVISIONAL - PROPOSED BY THE AUTHOR, AN AI ASSISTANT. NOT SIGNED OFF, NOT ACCEPTED.** Added with `docs/superpowers/specs/2026-12-29-signed-bluetooth-policy-design.md`. Tested on the host and in QEMU with a simulated controller and sensor. No board has a working radio yet. The acceptance of H-21 does not cover this.

- **Hazardous situations:** (1) staff pair a sensor worn by another person, or one that imitates a listed address; (2) a new profile makes a sensor unusable that somebody relies on; (3) a sensor goes on being used that the site has just excluded.
- **Added 2026-12-30** (owner decision: apps get full access to Bluetooth; the agent finds, connects to and talks with Bluetooth devices): (4) an app pairs a sensor and confirms the six digits with no person comparing them, so a device in the middle or the wrong sensor is paired with "identity proven"; (5) on a device without a signed policy an app switches the radio off or removes a pairing that somebody relies on; (6) the agent connects to the wrong device, or writes a value to a device, by its own mistake or because text from a device or a document steered its model; (7) a value the agent reads leaves the device with its step output; (8) (owner decision later the same day: the agent pairs and uses passwords) the agent pairs a device it connected and says yes to the six digits, which nobody compared, so a faked or wrong device is paired and stays saved until an Admin removes it.
- **Severity (provisional):** **4 Critical** (worst credible: a decision based on another person's readings). Probability is not evaluated.
- **Risk-control measures (AC-021, with AC-020):**
  1. At `high` only listed sensors that were paired with a six-digit code can be used, also by an Admin; at `standard` everything else needs an Admin.
  2. An independent second person approves the profile and reads every address; `basic` and a lowered level are marked.
  3. A sensor in use is not cut off: its link goes on until the app ends.
  4. A policy that cannot be read refuses every use and shows in the report.
  5. Bluetooth readings have no path to the vitals screens or an alarm; they reach apps only.
  6. Apps (2026-12-30): under a signed policy an app counts as staff, never as the Admin: it pairs only what the policy lets staff pair, with a code where the level asks for one, and cannot switch the radio, remove a pairing or push one out. A signed app needs the right `bluetooth-manage`. An app answers only a pairing an app started. A saved pairing is never replaced.
  7. Agent (2026-12-30): it never switches the radio or removes a pairing, and its line never carries a sign-in. It uses only links it opened itself, so a sensor a person or an app connected is out of its reach. Since the owner's second decision of that day it pairs a device it connected and answers the six digits itself, with the rights of an app (under a signed policy: what staff may pair, with a code where the level asks for one); this is a new situation (8); measures: a pairing whose digits only the agent confirmed is saved as paired without a code, where the policy needs a code its yes is refused and a person answers, and all of it is refused while a remote model is in use (owner: passwords and pairing digits with the local model only). Connect, disconnect, read, write, notifications and pairing need autonomy `full` or a typed yes. A value it reads is withheld while a remote model is in use. The signed policy binds it like everybody else.
- **Residual limits:** the device cannot know who wears a sensor; an address can be faked, and `basic` pairs without proof; staff are not identified; with an app that never ends, an excluded sensor stays usable until a restart. Since 2026-12-30: the device cannot check that an app showed the digits to a person; a device without a signed policy has none of the limits of measure 6 except the right of a signed app; at autonomy `full` nothing but measure 7 stands between a steered model and a write to a device the agent connected; with a model on the device a value the agent reads is in the console log; a pairing the agent confirmed proves nothing about which device it is; it is listed as paired without a code, but until the link is closed the status line still calls it proven.
- **Open:** probability and residual evaluation, a board run with a real sensor, site guidance on the level, sign-off. Since 2026-12-30 also: guidance for app authors on the six digits, a decision whether a device without a signed policy may be used with patients, tests of the app and agent paths under a signed policy and with a remote model (not run).

---

## 6. Risk-control implementation matrix

This matrix maps each hazard to the UCF controls that implement the risk-control measures cited above.

| Hazard | UCF controls (technical) | UCF controls (organizational / labeling) |
|--------|--------------------------|------------------------------------------|
| H-01 Corrupted imaging | SDLC-006, FUZZ-001, LOG-001, CLASS-001 (Class C process) | Pre-release clinical-workflow validation SOP; labeling |
| H-02 Unauthorized PHI access | CR-001, CR-002, CR-004, CR-007, DP-001, NET-001, AC-001, AC-002, LOG-001, SBX-001 | BAA; physical-access SOP; least-privilege provisioning SOP |
| H-03 Availability loss | SDLC-006, SLM-001, CLASS-001, LOG-001, AVL-001 (watchdog / fault response, board verification pending) | Customer fallback workflow SOP |
| H-04 Update regression | SDLC-002, SDLC-005, SDLC-006, PMS-001, UPD-001 | Change-control SOP; rollout playbook |
| H-05 Sandbox escape | SBX-001, LOG-001, FUZZ-001, CLASS-001 | Plugin signing policy; allow-list SOP |
| H-06 Audit-log tampering | LOG-001, LOG-003, LOG-005, AC-001 | Audit-role provisioning SOP |
| H-07 Adversarial ML | CLASS-001 (Class B process), SLM-001 | Model-card review SOP; clinician-training labeling |
| H-08 Unpatched CVE | VDP-001, SDLC-004, SDLC-003, SOUP-001, PMS-001, UPD-001 | Hot-fix SOP; customer patch-application SOP |
| H-09 … H-15 | not yet evaluated (§5.9) | — |
| H-16 AI detection overlay | provisional, not board-verified (§5.10): age policy, state banners, same-frame pairing, text label and no logging, local-console-only start | Labeling that the operator decides; operator training; clinical sign-off (all open) |
| H-17 Voice interface | DRAFT (§5.11): transcripts never audited; Ctrl-C; remote-model refusal in `audio.talk` unless `allow_remote=True` | Labeling, training, usability study (all open) |
| H-18 Conversational / ambient AI | DRAFT (§5.12): answer-policy LOW CONFIDENCE warning, did-you-mean held for y/n, agent policies and approvals (H-15), interaction log metadata only | Labeling that it is not a clinical source; BA agreement before text capture; validation (all open) |
| H-19 Sending measurements to an EHR | PROVISIONAL (§5.13): AC-018, host and QEMU tests in test mode only, not verified | Clinician training to check patient and values; code-table review; sign-off (all open) |
| H-20 Medical access for apps and the agent | PROVISIONAL (§5.14): AC-019, AC-016, AC-018, SBX-001; host and QEMU tests in test mode only, not verified | Site decides who may approve and which apps; training to read the panel; labeling for unattended sends; sign-off (all open) |
| H-21 Device management: restart and lock | Accepted by the owner 2026-12-27 (§5.15): AC-020; host and QEMU tests only, not verified on a board | Site rule on when a device may be locked or restarted; keeping of the management key (both open) |
| H-22 Bluetooth sensors under a signed policy | PROVISIONAL (§5.16): AC-021, AC-020; app and agent limits of 2026-12-30; host and QEMU tests with a simulated sensor only, not verified | Site chooses the level and lists the sensors; staff compare the six digits; app authors show the digits to a person; site decides on devices without a policy and on the agent's autonomy; sign-off (all open) |

(UCF control IDs marked **(planned)** are tracked as gap items in `UCF_CONTROLS.yaml` and in the SP-2/SP-3 readiness program.)

---

## 7. Residual-risk acceptance

After application of all controls in §5–§6, every residual risk in this file falls in the **A** (Acceptable) zone of the matrix in §3, **except H-16 (§5.10), H-17 (§5.11), H-18 (§5.12), H-19 (§5.13), H-20 (§5.14) and H-22 (§5.16), whose residual risks are NOT accepted** pending the items listed there (H-17, H-18, H-19, H-20 and H-22 are AI-drafted and unreviewed). **H-21 (§5.15) has no zone, because its probability is not evaluated; Okyaz Eminaga (owner) accepted its residual risk on 2026-12-27 as described there.**

Per ISO 14971:2019 §8, the executive responsible for risk management acknowledges and accepts the overall residual risk. Acceptance is **deferred to organizational bootstrap**:

| Role | Name | Signature | Date |
|------|------|-----------|------|
| Quality Manager | ________________ | ________________ | __________ |
| Medical Director / Clinical Lead | ________________ | ________________ | __________ |
| CISO | ________________ | ________________ | __________ |
| Executive Sponsor | ________________ | ________________ | __________ |

Acceptance is conditional on the planned controls (SBX-001, LOG-003, SDLC-003, SDLC-002, AVL-001 board verification, hot-fix SOP) and on the evaluation of H-09 … H-15 being closed within the timelines in the readiness program.

---

## 8. Post-market feedback loop

Per ISO 14971:2019 §10 and IEC 62304 §6, post-market information is fed back into this risk file:

- `docs/compliance/POST_MARKET_SURVEILLANCE.md` (PMS-001) — collects field reports, complaints, near-miss events.
- `docs/compliance/ANOMALY_LOG.md` — tracks every anomaly through to disposition.
- `docs/compliance/VULN_DISCLOSURE.md` — handles externally-reported security vulnerabilities; severe vulnerabilities trigger a re-evaluation of the linked hazard(s).

Any field finding that newly indicates a hazard, or that changes the severity / probability estimates of an existing hazard, triggers a re-evaluation of the corresponding record in §5 and an update to this file under change control.

---

## 9. Re-evaluation cadence

This document is re-evaluated:

1. **At every major release** — review of all H-XX records; update of severity / probability estimates if data has changed; addition of new hazards if any.
2. **Upon any new hazard discovered** — by field report, complaint, internal hazard analysis, or external research.
3. **Per ISO 14971:2019 §10** — any post-market information that suggests a previously-unknown hazard, an underestimated risk, or a no-longer-acceptable benefit-risk balance.
4. **Upon any architectural change** — particularly SBX-001 (sandbox isolation) which changes the H-05 calculus, or LOG-003 (external audit shipping) which changes H-06.
5. **Upon any change to the IEC 62304 software classification** — re-evaluate per `IEC62304_SOFTWARE_CLASSIFICATION.md`.
6. **At least annually** even if no other trigger fires.

---

## 10. Cross-reference to cybersecurity risk register

Per IEC 81001-5-1:2021 §4.6, the cybersecurity risk register (`docs/compliance/risks.yaml`) and this patient-safety risk file are mutually integrated. Every risk in `risks.yaml` flagged `patient_safety: true` maps into one or more hazards above:

| Cyber risk | `patient_safety` flag | Hazard(s) in this file |
|------------|:---------------------:|------------------------|
| R-002 — Unauthorized kernel-admin access via stolen credential | false | H-02 |
| R-004 — DICOM parser memory corruption → arbitrary code execution | **true** | H-01 |
| R-005 — MicroPython sandbox escape → kernel compromise | **true** | H-05, H-03, H-15 |
| R-007 — AES key compromise via memory dump (no HSM, no FDE) | false | H-02, H-14 |
| R-008 — Audit log tampering by privileged insider | false | H-06, H-11 |
| R-010 — Patient-safety harm from unpatched CVE in deployed fleet | **true** | H-04, H-08 |
| R-011 — Insider exfiltrates PHI via unaudited Python script | false | H-02, H-15 |
| R-016 — Adversarial ML attack on medical imaging pipeline | **true** | H-07 |
| R-022 — Audit log buffer overflow under burst load | false | H-06 |
| R-023 — Stale SOUP / outdated dependencies introduce known CVEs | false | H-08 |
| R-024 — Inadequate code coverage hides defects | **true** | H-01, H-04 |
| R-035 — Quantum-vulnerable asymmetric cryptography — harvest-now-decrypt-later and forge-later | false | H-02, H-04 |
| R-036 — External header device misbehaves, or an app writes the wrong device on a hardware bus | false | H-03, H-15 |
| R-040 — AI detection overlay misleads the operator (missed, false, stale or mismatched result) | **true** | H-16 |
| R-045 — A result is sent to an EHR wrongly, twice, or believed sent when it was not | **true** | H-19 |
| R-047 — An app or the agent sends results nobody checked, or of another person, or misleads with an answer from the records | **true** | H-20 |
| R-048 — A management profile restarts or locks a device somebody depends on, or is signed by the wrong person | **true** | H-21 |
| R-049 — A device uses the wrong Bluetooth sensor, or loses the right one through a policy | **true** | H-22 |

When a new cyber risk is added to `risks.yaml`, the `patient_safety` flag determines whether a new hazard or an update to an existing hazard is required here.

---

## 11. References

- **ISO 14971:2019** — Application of risk management to medical devices
- **IEC 62304:2006+A1:2015** — Medical device software — Software life cycle processes (§7 Software risk management process)
- **IEC 81001-5-1:2021** — Health software and health IT systems safety, effectiveness and security — Part 5-1 (§4.6 integration of safety and security)
- **FDA** — Cybersecurity in Medical Devices: Quality System Considerations and Content of Premarket Submissions (2023)
- **AAMI TIR57:2016** — Principles for medical device security — Risk management
- Internal: `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md` (CLASS-001)
- Internal: `docs/compliance/risks.yaml` (cybersecurity risk register)
- Internal: `docs/compliance/UCF_CONTROLS.yaml` (UCF control catalogue)
- Internal: `docs/compliance/POST_MARKET_SURVEILLANCE.md` (PMS-001)
- Internal: `docs/compliance/ANOMALY_LOG.md`
- Internal: `docs/compliance/VULN_DISCLOSURE.md`
- Internal: `docs/compliance/RISK_REGISTER.md`, `docs/compliance/RISK_TREATMENT_PLAN.md`

---

## 12. Change log

| Date | Version | Change |
|------|---------|--------|
| 2026-05-06 | 1.0 | Initial risk file, hazards H-01 … H-08. |
| 2026-09-29 | 1.1 | Truth pass (docs/OS_GAP_REVIEW_2026-09-29.md platform-boot-time-power-v01, medical-protocols-compliance-15/v01): H-03 credits the FAULT watchdog / crash record (AVL-001) only as QEMU-verified and keeps the residual open until board verification; H-02 at-rest measure corrected to the EFS2 cipher; nine nonexistent UCF ids replaced by real controls; §10 titles aligned with risks.yaml; H-09 … H-15 identified, evaluation pending. |
| 2026-12-10 | 1.2 | H-16 AI detection overlay misleads the operator added (provisional, not signed off); R-040 cross-referenced. |
| 2026-12-23 | 1.3 | H-19 sending measurements to an EHR added (provisional, not signed off); R-045 cross-referenced. |
| 2026-12-24 | 1.4 | H-20 medical access for apps and the agent added (provisional, not signed off); R-047 cross-referenced. |
| 2026-12-26 | 1.5 | H-21 device management (restart and lock) added (provisional, not signed off); R-048 cross-referenced. |
| 2026-12-27 | 1.6 | H-21 and R-048 accepted by Okyaz Eminaga (owner); probability, board verification and the signatures of §7 stay open. |
| 2026-12-29 | 1.7 | H-22 Bluetooth sensors under a signed policy added (provisional, not signed off); R-049 cross-referenced. |
| 2026-12-30 | 1.8 | H-22 widened after the owner's decisions to open Bluetooth to apps (switch, pairing, removing a pairing) and to the agent (find, connect, read, write, and pairing a device it connected): situations 4 to 8, measures 6 and 7, new residual limits. Still provisional, not signed off; R-049 likelihood 2 to 3 (estimate). |
