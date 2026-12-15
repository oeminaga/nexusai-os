# Data Subject Rights — Handling Procedure

**UCF control:** PRIV-002 (part 2 of 2; see `PRIVACY_NOTICE.md` for part 1)
**Standard alignment:**

- HIPAA §164.524 (right of access)
- HIPAA §164.526 (right to amend)
- HIPAA §164.522 (right to request restrictions and confidential communications)
- HIPAA §164.508 (uses requiring authorization, including psychotherapy notes)
- GDPR Art. 12-22 (data subject rights and modalities)
- 21st Century Cures Act — information-blocking provisions for
  Electronic Health Information (EHI), 45 CFR Part 171
- ISO/IEC 27701:2019 A.7.3 (Obligations to PII principals)
- UK ICO right-of-access guidance

Operational counterpart of `PRIVACY_NOTICE.md`. This document tells
the privacy operations team **how** to handle a Data Subject Request
(DSR) end-to-end.

---

## 1. Intake

### 1.1 Channels

| Channel | Status |
|---|---|
| Email: `privacy@nexusai.example` | placeholder until SP-1 (production address provisioned by ops) |
| Web form (customer portal) | planned (SP-3 follow-up) |
| Postal mail | accepted; routes to privacy team |
| Phone | accepted via support line; ticket created same as web |

Requests received through any channel are logged into the DSR queue
with a unique ticket ID and intake timestamp. The intake timestamp
**starts the SLA clock** (§4).

### 1.2 Forwarded customer requests

When the requester is a **patient of a NexusAI customer** (covered
entity / controller), default response: forward to the customer with
the patient's consent, since the customer holds the direct
relationship and the authoritative record. NexusAI assists where
contractually obligated under the BAA / DPA.

When the requester is a **direct data subject of NexusAI**
(security-disclosure correspondent, NexusAI service-account holder),
NexusAI processes the request directly.

---

## 2. Identity verification

### 2.1 Principle

PHI / PII is **not disclosed** without identity verification proportional
to the sensitivity of the data. Over-verification is itself a privacy
risk (collecting more identifiers than needed).

### 2.2 Acceptable proofs

| Sensitivity | Verification level | Acceptable proofs |
|---|---|---|
| Low (public-domain data, no PHI) | name + email match | reply from on-file email |
| Medium (NexusAI service-account) | email + 2FA challenge | OTP from registered device |
| High (PHI access / amendment) | multi-factor: ID + on-file detail + out-of-band confirmation | gov ID copy (redacted to MRZ) + on-file phone callback + recent transaction-detail challenge |
| Authorized representative | signed authorization + ID | written authorization (HIPAA-compliant), representative's ID |
| Parent of minor | proof of parental relationship + minor's ID | birth certificate / court order; varies by state for adolescents |

### 2.3 Failed verification

After three failed verification attempts, the request is **not**
denied — it is escalated to a senior privacy officer who attempts an
alternative verification path (e.g., postal-mail challenge to address
on file). All attempts are logged.

### 2.4 Documentation

Verification proofs are reviewed and **not retained** beyond the time
required to make the verification decision; the audit log records that
verification occurred and the decision rationale, but **not** the
proof material itself.

---

## 3. Triage

Each request is categorized:

| Category | GDPR | HIPAA |
|---|---|---|
| Access | Art. 15 | §164.524 |
| Rectification / amendment | Art. 16 | §164.526 |
| Erasure | Art. 17 | (not a direct HIPAA right; see §6 carve-outs) |
| Portability | Art. 20 | partial via Cures Act EHI export |
| Restriction | Art. 18 | §164.522(a) |
| Objection | Art. 21 | partial via §164.522 |
| Automated-decision-making | Art. 22 | n/a |
| Complaint | n/a (handled separately) | n/a (handled separately) |

A single intake may cover multiple categories — each is tracked with
its own SLA.

---

## 4. SLAs

| Regulation | Initial response | Substantive response | Extension |
|---|---|---|---|
| GDPR | "without undue delay" — practical = within 5 business days | 30 calendar days | +60 days with written notice + reason |
| HIPAA — access | n/a | 30 calendar days | +30 days with written notice |
| HIPAA — amendment | n/a | 60 calendar days | +30 days with written notice |
| 21st Century Cures Act — EHI export | varies by request type | per ONC information-blocking rule | per rule |
| Other US states (CCPA/CPRA, VCDPA, CPA, CTDPA, UCPA) | varies | typically 45 days | typically +45 |

The SLA clock pauses for **identity-verification correspondence**
only when the request lacks information needed to identify the data
subject; it does not pause once a request is verified.

---

## 5. Per-request workflow

### 5.1 Access (GDPR 15 / HIPAA 164.524)

1. Verify identity per §2.
2. Query systems holding personal data of the verified subject:
   - Customer-facing systems (when NexusAI is direct controller)
   - NexusAI side audit log entries that reference the subject
   - Support-ticket archive
3. Compile a copy:
   - Categories of data
   - Purposes of processing
   - Recipients / categories of recipients
   - Retention or criteria for retention
   - Source of data (where not from the subject)
   - Existence of automated decision-making (and logic, if any)
4. **Redact** other patients' PHI, internal trade-secret commentary
   that does not contain the subject's PHI, and identifiers of NexusAI
   personnel beyond name + role.
5. **Psychotherapy notes** (HIPAA §164.508(a)(2)) are excluded from
   right-of-access by default — flag for legal review if the request
   plausibly covers them.
6. Deliver in machine-readable format (CSV / JSON / FHIR) for GDPR
   Art. 15(3) and Cures Act compliance, plus a human-readable PDF.
7. Log delivery with no PHI in the audit log; retain shipment receipt.

### 5.2 Rectification / amendment (GDPR 16 / HIPAA 164.526)

1. Verify identity.
2. Determine source-of-truth — for clinical data this is typically the
   covered entity, not NexusAI. Forward when applicable.
3. For NexusAI-controlled data: validate the proposed correction
   (factual basis required); apply it with a tombstone of the prior
   value retained for audit (HIPAA §164.526(d) requires retention of
   the original record + the amendment).
4. **HIPAA §164.526 denial grounds**: data not created by NexusAI; data
   not part of the designated record set; data not available for
   inspection under §164.524; data is accurate and complete.
5. Notify recipients who received inaccurate data (§164.526(c)(3)).

### 5.3 Erasure (GDPR 17)

1. Verify identity.
2. Apply the **erasure carve-outs** in §6.
3. For data not covered by carve-outs: erase from active systems and
   schedule erasure from backups per the customer's BAA / DPA.
4. Confirm erasure to the data subject; log the confirmation
   (no PHI).

### 5.4 Portability (GDPR 20)

1. Verify identity.
2. Output data the subject provided (Art. 20 limits portability to
   data the subject provided, processed by automated means, on
   consent or contract basis).
3. Format: machine-readable, structured, commonly-used (FHIR for
   clinical data; CSV/JSON for non-clinical).
4. Where technically feasible, transmit directly to the subject's
   chosen recipient.

### 5.5 Restriction (GDPR 18 / HIPAA 164.522(a))

1. Verify identity.
2. Apply the restriction in the system that holds the data:
   - Tag records as "restricted" — not deleted, not actively processed
     beyond storage
3. **HIPAA**: covered entity may decline restriction except for
   restrictions on disclosures to a health plan when the patient has
   paid out-of-pocket in full (§164.522(a)(1)(vi)) — that one is
   mandatory.
4. Notify the subject of restriction; log.

### 5.6 Objection (GDPR 21)

1. Verify identity.
2. If the basis is legitimate-interest (Art. 6(1)(f)): NexusAI must
   demonstrate compelling legitimate grounds that override the
   subject's interests, or stop processing.
3. If the basis is direct marketing: must stop processing.
   *(NexusAI does not engage in direct marketing of patient data.)*
4. If the basis is research or statistics (Art. 21(6)): may continue
   if processing is necessary for a task in the public interest.

### 5.7 Automated decision-making (GDPR 22)

NexusAI does not currently make solely-automated decisions producing
legal or similarly significant effects on data subjects. Plug-in
clinical-decision-support outputs are advisory only — see the
DPIA-2026-001 example. If this changes, this section will be updated
with the safeguards required by Art. 22(3).

### 5.8 Edge cases

#### 5.8.1 Parent of minor

- Below local age of majority for medical decisions (varies — typically
  12-17 in US states): parent has access by default, but **adolescent
  carve-outs** apply for sensitive categories (mental-health,
  reproductive, substance-use) per state law.
- The privacy team must check the customer covered entity's policy
  before disclosing.

#### 5.8.2 Deceased data subjects

HIPAA: protections continue for **50 years** post-death (§164.502(f)).
GDPR: does not apply to deceased persons but member-state law may
extend protections.

#### 5.8.3 Joint controllers / processors

When NexusAI is a processor, requests are forwarded to the controller
within 5 business days; the BAA / DPA governs the SLA back to the
data subject.

---

## 6. Erasure carve-outs

GDPR Art. 17(3) lists exemptions from the right to erasure. For
NexusAI's medical-device context, these are the most common:

| Carve-out | Basis | Effect |
|---|---|---|
| HIPAA medical-record retention | 45 CFR §164.530(j)(2) — ≥ 6 years from creation or last effect date | Cannot erase audit log entries below the retention threshold |
| FDA Design History File | 21 CFR 820.30(j) — ≥ 10 years | Cannot erase regulatory records |
| Legal-claims preservation | GDPR Art. 17(3)(e) | Cannot erase data subject to active or anticipated litigation hold |
| State laws on minors / adolescents | varies | Can require longer or shorter than HIPAA defaults |
| EU MDR / IVDR | EU regulations | Device incident records preserved per MDR / IVDR retention |

When erasure is partially honored (e.g., active-system erasure but
retention-bound archive preservation), the response to the subject
**must** explain which categories were erased and which were retained
and why.

---

## 7. Audit trail

Every DSR is logged to `AUDIT_LOG` (see `src/kernel/audit.rs` for
in-device events; the privacy-team ticketing system for organizational
events). Audit fields:

- DSR ticket ID
- Intake timestamp
- Category(s)
- Identity-verification outcome (yes/no, method, no proof material)
- Decision (granted / partially granted / denied with §6 carve-outs)
- Decision-maker
- Delivery timestamp
- **No PHI** in the audit fields — references by ticket ID only

Audit retention: **≥ 10 years** (FDA + customer-jurisdiction maxima).

---

## 8. Denial criteria

A DSR may be denied (in whole or in part) only on these grounds:

| Ground | GDPR | HIPAA |
|---|---|---|
| Identity verification failed | implicit | implicit |
| Request is manifestly unfounded or excessive | Art. 12(5) | n/a; reasonable-cost-based fee allowed for copies |
| Risk to another individual's life or safety | Art. 23 (member-state law) | §164.524(a)(3)(i) |
| Information references another individual whose privacy would be infringed | Art. 15(4) | §164.524(a)(3)(iii) |
| Psychotherapy notes (HIPAA only) | n/a | §164.524(a)(1)(i) |
| Information compiled for legal proceedings | Art. 23 | §164.524(a)(1)(ii) |
| Subject not entitled (e.g., GDPR not applicable) | Art. 12 | n/a |

Every denial includes:

- The specific ground above
- The data subject's right to lodge a complaint (OCR for HIPAA;
  supervisory authority for GDPR)
- The data subject's right to seek judicial remedy

### 8.1 Appeals

A denied subject may appeal:

- HIPAA: §164.524(a)(4) — reviewable denial requires a designated
  reviewing official not involved in the original decision
- GDPR: lodge complaint with supervisory authority (Art. 77) or
  judicial remedy (Art. 79)

---

## 9. Bulk requests / vexatious requests

GDPR Art. 12(5) and HIPAA §164.524(c)(4) permit refusal or charge for
**manifestly unfounded or excessive** requests, particularly repetitive
ones. Default posture: **honor first request free, second within 12
months at cost recovery, third+ requires escalation**.

"Vexatious" is a high bar — repetition alone is not enough; there must
be no reasonable purpose. When in doubt, honor the request and consult
DPO / legal.

Bulk requests on behalf of multiple subjects (e.g., from advocacy
groups, journalists, regulators):

- **Regulator** — process per regulator instruction; no fee
- **Authorized representative for multiple subjects** — verify each
  authorization separately; no bulk shortcut
- **Other** — DPO escalation; rarely will be acceptable to fulfill

---

## 10. Cross-references

- Privacy notice (customer-facing): `docs/compliance/PRIVACY_NOTICE.md`
- DPIA template: `docs/compliance/DPIA_TEMPLATE.md`
- Anomaly log: `docs/compliance/ANOMALY_LOG.md` — DSR-related defects
  (e.g., a system not honoring a restriction tag) become anomalies
- Post-market surveillance: `docs/compliance/POST_MARKET_SURVEILLANCE.md`
  — DSR statistics aggregated into monthly PMS reports
- Audit log implementation: `src/kernel/audit.rs`
