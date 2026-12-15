# Data Protection Impact Assessment — Template

**UCF control:** PRIV-001
**Standard alignment:**

- GDPR Art. 35 (Data Protection Impact Assessment)
- GDPR Art. 36 (Prior consultation with supervisory authority)
- ISO/IEC 27701:2019 A.7.2.5 (PIA)
- ICO DPIA guidance (UK)
- HIPAA Security Rule §164.308(a)(1)(ii)(A) (Risk analysis) — DPIA
  reuses output for the security-rule risk analysis where overlap exists
- EU EDPB Guidelines on DPIA (WP248 rev.01)

This document is the **template form**. To use it: copy this file to
`docs/compliance/dpias/<feature-or-project-id>.md` and fill in each
section. Sign-off requires DPO (when org is bootstrapped) plus the
feature owner.

A DPIA is **mandatory** for any of:

- New processing involving health data, biometric data, or other
  special-category data (GDPR Art. 9)
- Large-scale or systematic monitoring
- New use of a technology with novel privacy implications (e.g., new
  ML model trained on PHI)
- Any change to data flows affecting cross-border transfer
- Any change increasing the risk profile of an existing processing
  activity

---

## 1. DPIA metadata

| Field | Value |
|---|---|
| DPIA ID | `<DPIA-YYYY-NNN>` |
| Date initiated | `<YYYY-MM-DD>` |
| Date approved | `<YYYY-MM-DD>` |
| Author | `<name, role>` |
| Reviewer (engineering) | `<name, role>` |
| Reviewer (DPO) | `<name>` (or `pending DPO appointment`) |
| Status | draft / under-review / approved / superseded |
| Next review due | `<YYYY-MM-DD>` (default: 12 months) |
| Supersedes | `<DPIA-ID>` if applicable |

---

## 2. Project / feature description

Plain-language description (200–500 words) of:

- What the feature does
- Why it is being introduced or changed
- Who the users are
- Where in the codebase it lives (file paths)
- What it replaces, if anything

This section is the basis for everything below. If you cannot describe
the feature without using internal jargon, the DPIA is not yet ready
for review.

---

## 3. Personal data categories

Categorize per ISO 27701 / GDPR. Do **not** list specific data values —
only categories.

| Category | Specific data items | Volume / cardinality |
|---|---|---|
| Identifiers | e.g., patient ID, MRN, device serial | per-record / aggregate |
| Demographics | e.g., date of birth, sex | … |
| Health data (Art. 9) | e.g., diagnosis code, imaging data, medication | … |
| Biometric data (Art. 9) | e.g., facial recognition vectors | … |
| Genetic data (Art. 9) | e.g., genomic sequence, variant calls | … |
| Technical telemetry | e.g., device IP, kernel version, error codes | … |
| Audit trail | e.g., login events, data-access events | … |

Flag every Art. 9 category — they require an additional lawful basis
beyond Art. 6.

---

## 4. Data subjects

Categorize the natural persons whose data is processed:

- Patients
- Clinicians
- Administrative staff
- Researchers (if applicable)
- Children / minors (special protections under GDPR Art. 8)
- Vulnerable adults

For each, note whether the data subject has a **direct relationship**
with NexusAI or with the customer (covered entity / controller).

---

## 5. Lawful basis

### 5.1 GDPR Art. 6 (general)

Pick one (and only one) per processing purpose:

- 6(1)(a) Consent
- 6(1)(b) Contract
- 6(1)(c) Legal obligation
- 6(1)(d) Vital interests
- 6(1)(e) Public task
- 6(1)(f) Legitimate interests (requires LIA — Legitimate Interests
  Assessment)

### 5.2 GDPR Art. 9 (special category) — required if §3 includes Art. 9

Pick one:

- 9(2)(a) Explicit consent
- 9(2)(b) Employment / social security
- 9(2)(c) Vital interests
- 9(2)(d) Not-for-profit body
- 9(2)(e) Made public by data subject
- 9(2)(f) Legal claims
- 9(2)(g) Substantial public interest
- 9(2)(h) Health / social care
- 9(2)(i) Public health
- 9(2)(j) Archiving / research

For health-care delivery, 9(2)(h) is the typical basis combined with
6(1)(b) or 6(1)(c).

### 5.3 HIPAA basis (US)

- Treatment, Payment, or Health-care Operations (TPO) — §164.506
- Authorization — §164.508
- Required-by-law — §164.512
- Other (specify)

Document the **minimum-necessary** assessment (§164.502(b)) for
non-treatment uses.

---

## 6. Processing purposes

List each distinct purpose. **Each purpose must have its own lawful
basis** (GDPR purpose-limitation principle).

| Purpose | Lawful basis (Art. 6) | Lawful basis (Art. 9) | HIPAA basis |
|---|---|---|---|
| | | | |

---

## 7. Data flows

Describe (text or link to diagram) where the data:

- Originates (collection point)
- Flows through (in-memory, on-disk, network)
- Is stored (at-rest locations)
- Is shared (recipients)
- Is deleted (retention end-state)

A simple text data-flow is acceptable:

```
patient device → NexusAI kernel (in-memory) → encrypted FS
  → customer EHR via outbound TLS (HMAC + signature)
  → audit trail (data-hash only, no PHI)
```

For complex flows, attach a diagram in the DPIA folder.

---

## 8. Storage locations + retention

| Storage | Location | Encryption | Retention | Deletion mechanism |
|---|---|---|---|---|
| In-memory | kernel RAM | n/a — zeroized on use | volatile | `zeroize` Drop impl |
| At-rest | encrypted FS (ChaCha20) | yes | per customer policy | secure-erase on key destruction |
| Audit log | kernel `AUDIT_LOG` | data-hash only (no PHI) | ≥ 6 years (HIPAA) | rolled to archive |
| Telemetry | … | … | … | … |

---

## 9. Recipients / processors

| Recipient | Role | Location | BAA / SCC status | Sub-processors |
|---|---|---|---|---|
| `<name>` | controller / processor / sub-processor | jurisdiction | signed `<date>` / pending | listed |

A BAA is required for every HIPAA processor. SCCs (or equivalent —
UK IDTA, Swiss DPA) are required for every transfer outside the EEA
without an adequacy decision.

---

## 10. International transfers

| From | To | Safeguard | Adequacy decision? |
|---|---|---|---|
| `<EU>` | `<US>` | SCCs + supplementary measures (encryption, no plaintext access by US processor) | no |

If supplementary measures are encryption-based, they must be
documented here and traced to UCF crypto controls.

---

## 11. Technical and organizational measures (TOMs)

Map each measure to a UCF control where possible (UCF IDs in
`docs/compliance/UCF_CONTROLS.yaml`).

| Risk area | TOM | UCF link |
|---|---|---|
| Confidentiality | AES-256-GCM at rest, TLS 1.3 in transit | UCF-CRYPTO-* |
| Integrity | HMAC-SHA256, signed releases | UCF-INTEGRITY-* |
| Availability | A/B OTA, monotonic counter, replay protection | UCF-AVAIL-* |
| Access control | RBAC + audit (`src/kernel/rbac.rs`) | UCF-ACCESS-* |
| Pseudonymization | (if applicable) | … |
| Audit trail | `AUDIT_LOG` data-hash only, no PHI | UCF-AUDIT-* |
| Key management | per-boot CSPRNG or provisioned-HMAC | UCF-KEYS-* |
| Incident response | VDP-001 + PMS-001 + ANOM-001 | UCF-IR-* |

---

## 12. Risk assessment

For each privacy risk: scenario → likelihood → impact → mitigation →
residual.

Use a 1–5 scale on both axes; residual must be ≤ 6 (likelihood ×
impact) for the DPIA to proceed without supervisory consultation.

| # | Risk scenario | Likelihood (1-5) | Impact (1-5) | Mitigation | Residual |
|---|---|:-:|:-:|---|:-:|
| R1 | … | | | | |

A residual ≥ 12 (out of 25) **requires** GDPR Art. 36 prior
consultation with the supervisory authority.

---

## 13. Data-subject rights handling

Describe how each right is honored for this feature:

| Right | Mechanism for this feature |
|---|---|
| Access (GDPR 15 / HIPAA 164.524) | … |
| Rectification (GDPR 16 / HIPAA 164.526) | … |
| Erasure (GDPR 17) | … (note HIPAA retention carve-outs — see PRIV-002 and docs/compliance/DSR_HANDLING.md) |
| Portability (GDPR 20) | … |
| Restriction (GDPR 18) | … |
| Objection (GDPR 21) | … |
| Automated-decision-making (GDPR 22) | … if applicable |

---

## 14. Consultation

| Consultation | Status | Date |
|---|---|---|
| DPO sign-off | … | … |
| Supervisory-authority consultation (Art. 36) — if residual ≥ 12 | … | … |
| Customer / covered-entity consultation | … | … |
| Affected data-subject groups (where appropriate) | … | … |

---

## 15. Decision

- [ ] Proceed without further mitigations
- [ ] Proceed with mitigations listed in §12
- [ ] Do not proceed (justify)

Approved by: `<DPO + feature owner + CISO>` on `<YYYY-MM-DD>`.

---

## 16. Review cadence

- **Annual** review (default)
- **Triggered** review on any of:
  - Material change to data flows
  - Change of processor / sub-processor
  - Change of cross-border transfer mechanism
  - New regulatory guidance affecting Art. 9 or HIPAA processing
  - Anomaly that exposes a privacy gap

---

# Worked example — NexusAI MicroPython sandbox PHI access

The following is an example DPIA filled in for a hypothetical (but
plausible) feature: extending the MicroPython sandbox to allow Python
plug-ins to read PHI fields from in-memory FHIR resources.

## 1. DPIA metadata

| Field | Value |
|---|---|
| DPIA ID | DPIA-2026-001 |
| Date initiated | 2026-05-06 |
| Date approved | (pending) |
| Author | platform-engineering |
| Reviewer (engineering) | security-engineering |
| Reviewer (DPO) | pending DPO appointment |
| Status | draft |
| Next review due | 2027-05-06 |
| Supersedes | — |

## 2. Project / feature description

Add a `_phi` MicroPython module that exposes `get_field(resource_id,
field_path)` to plug-in Python code. The motivation is to let
customer-authored Python plug-ins implement custom clinical-decision
logic without requiring kernel-side rebuilds. The feature lives at
`src/kernel/python.rs` (FFI) and `micropython_port/edgeos_mp.c`
(module registration). It replaces the current pattern where every new
clinical rule requires a Rust rebuild.

## 3. Personal data categories

| Category | Items | Volume |
|---|---|---|
| Identifiers | patient ID, MRN | per request |
| Health data (Art. 9) | diagnosis, medication, observation | per request |

## 4. Data subjects

Patients. Direct relationship with the customer covered entity, not
NexusAI.

## 5. Lawful basis

- Art. 6(1)(b) Contract (between covered entity and patient)
- Art. 9(2)(h) Health / social care
- HIPAA: TPO (treatment), with minimum-necessary applied per
  field-level access control

## 6. Processing purposes

| Purpose | Art. 6 | Art. 9 | HIPAA |
|---|---|---|---|
| Clinical-decision support via plug-in | 6(1)(b) | 9(2)(h) | TPO |

## 7. Data flows

```
encrypted FS (FHIR resource) → kernel decrypt → in-memory FHIR struct
  → MicroPython FFI (bounded read) → plug-in code (sandboxed)
  → plug-in result → kernel
```

PHI never leaves the kernel address space; the plug-in reads bytes
through FFI but cannot persist or transmit them without an explicit
audited capability call.

## 8. Storage locations + retention

| Storage | Encryption | Retention |
|---|---|---|
| In-memory FHIR struct | n/a (volatile) | request-scoped |
| Audit log entry | data-hash only | ≥ 6 years |

## 9. Recipients / processors

None outside the device boundary. Plug-in code runs in-process under
the MicroPython sandbox.

## 10. International transfers

None.

## 11. TOMs

| Risk | TOM | UCF |
|---|---|---|
| Plug-in exfiltration | sandbox restricts net + FS without explicit capability | UCF-PYSANDBOX-* |
| FFI boundary error | bounded read with length check; no `from_utf8_unchecked` | UCF-FFI-VALIDATION |
| Audit miss | every `_phi.get_field` call logs to `AUDIT_LOG` with `data_hash` of result | UCF-AUDIT-API |

## 12. Risk assessment

| # | Risk | L | I | Mitigation | Residual |
|---|---|:-:|:-:|---|:-:|
| R1 | Plug-in code reads more fields than necessary | 3 | 4 | Minimum-necessary enforcement: explicit field whitelist per plug-in capability grant | 6 |
| R2 | FFI bug exposes raw heap memory | 2 | 5 | Validated length, no `unchecked` UTF-8, fuzzing harness | 4 |
| R3 | Audit gap on plug-in errors | 3 | 3 | Audit on every entry to `_phi`, regardless of outcome | 4 |

All residuals ≤ 6 — proceeds without Art. 36 consultation.

## 13. Data-subject rights handling

| Right | Mechanism |
|---|---|
| Access | covered entity's existing patient portal |
| Rectification | covered entity's existing process |
| Erasure | bounded by HIPAA retention; plug-in result is request-scoped, not persisted |
| Portability | covered entity's FHIR export |
| Restriction | feature flag per patient via covered-entity admin UI |
| Objection | covered entity's existing process |
| Automated decision-making | n/a — plug-in output is decision-support, not automated decision |

## 14. Consultation

DPO sign-off pending. No Art. 36 needed (residual ≤ 6).

## 15. Decision

Proceed with mitigations in §12 — pending DPO sign-off.

## 16. Review cadence

Annual + on any change to plug-in capability model.
