# Privacy Notice — NexusAI OS

**UCF control:** PRIV-002 (part 1 of 2; see `DSR_HANDLING.md` for part 2)
**Standard alignment:**

- HIPAA §164.520 (Notice of Privacy Practices)
- GDPR Art. 13 (information to be provided where data is collected from
  data subject) + Art. 14 (data not obtained from data subject)
- ISO/IEC 27701:2019 A.7.3.1
- UK ICO transparency guidance
- California CCPA / CPRA notice-at-collection

This is a **template** notice that NexusAI customers (covered entities,
controllers) and end-users see. The notice is jurisdiction-aware:
sections marked **(EU/UK)** apply where GDPR / UK GDPR governs;
sections marked **(US)** apply where HIPAA governs; everything else is
universal.

**Last updated:** `<YYYY-MM-DD>` (substituted at publication).

---

## 1. Who we are

**NexusAI Inc.** ("NexusAI", "we", "our") is the developer of NexusAI
OS, a bare-metal medical-device operating system deployed by health-care
customers (hospitals, clinics, device-manufacturer partners).

In most deployments, the customer is the **HIPAA covered entity** or
the **GDPR controller**, and NexusAI is the **business associate** /
**processor** acting on the customer's instructions under a Business
Associate Agreement (BAA) and / or Data Processing Agreement (DPA).

**Contact:**

- General: `privacy@nexusai.example`
- Data Protection Officer (EU/UK): `dpo@nexusai.example`
  *(placeholder until DPO is appointed during SP-1)*
- Postal address: `<address-on-incorporation>`

When a customer is the controller, the customer's privacy notice
governs the patient relationship. This NexusAI notice describes what
NexusAI itself does with personal data.

---

## 2. What personal data we collect

| Category | Examples | Source |
|---|---|---|
| Identifiers | device serial, customer organization ID | customer onboarding |
| Health data | only when the device processes PHI/PHR on the customer's behalf — NexusAI does not retain health data outside the device | device runtime, governed by BAA |
| Technical telemetry | kernel version, error codes, performance counters, anonymized crash dumps with PHI redacted | device runtime |
| Service-account credentials | API keys, OTA-update authentication credentials | customer onboarding |
| Support-interaction data | support-ticket content, diagnostic exports (PHI-redacted by default) | customer-initiated support |

We do **not** train AI/ML models on customer health data. Where ML
features ship, models are pre-trained on disclosed datasets (see
model cards).

---

## 3. Why we process personal data

| Purpose | Description |
|---|---|
| Clinical care (on customer instructions) | Operating the medical device in the customer's care delivery — governed by the BAA |
| Medical-device function | Running, updating, monitoring NexusAI OS on customer devices |
| Regulatory compliance | Maintaining records required by FDA QSR (≥10 years), HIPAA, GDPR, MDR / IVDR |
| Security | Detecting and responding to vulnerabilities and attacks (see VDP-001, PMS-001) |
| Service improvement | Aggregated telemetry to improve product quality (no PHI) |
| Legal claims | Establishing, exercising, or defending legal claims |

---

## 4. Lawful basis

### 4.1 (US — HIPAA)

NexusAI processes PHI on behalf of the customer covered entity for
**Treatment, Payment, and Health-care Operations** (TPO) under
§164.506, subject to the **minimum-necessary** principle (§164.502(b)).
Other uses require an authorization (§164.508).

NexusAI does **not** sell PHI and does **not** use PHI for marketing.

### 4.2 (EU/UK — GDPR)

| Purpose | Art. 6 | Art. 9 (special category) |
|---|---|---|
| Clinical care (per customer DPA) | 6(1)(b) Contract | 9(2)(h) Health / social care |
| Regulatory compliance | 6(1)(c) Legal obligation | 9(2)(h) / 9(2)(i) |
| Security | 6(1)(f) Legitimate interest (LIA on file) | 9(2)(h) (incidental) |
| Service improvement (aggregated telemetry only) | 6(1)(f) | n/a (no Art. 9 data) |
| Legal claims | 6(1)(f) | 9(2)(f) |

### 4.3 Other jurisdictions

- **California (CCPA/CPRA)**: NexusAI does not sell or share personal
  information as defined under CCPA/CPRA. We process personal
  information for the business purposes described in §3.
- **Other US states**: Equivalent rights honored where state law applies
  (CO, CT, UT, VA, TX, OR, MT, IA — ongoing).
- **Other**: We honor jurisdiction-specific obligations as they arise.

---

## 5. Who we share personal data with

NexusAI shares personal data only with:

- **Sub-processors** — listed at `docs/compliance/SUB_PROCESSORS.md`
  (planned, SP-3); each under written contract with appropriate data-
  protection terms (BAA / SCCs as required)
- **Customers** — limited to data NexusAI processes for them under the BAA / DPA
- **Regulators** — as legally required (FDA, OCR, EU competent
  authorities, supervisory authorities)
- **Security partners** — under coordinated-vulnerability-disclosure
  process (VDP-001), strictly as needed for advisory coordination
- **Legal counsel** — as needed to establish, exercise, or defend
  legal claims

We do **not** share personal data with advertisers, data brokers, or
unrelated third parties.

---

## 6. International transfers

Where personal data flows from the EEA / UK / Switzerland to NexusAI's
US infrastructure, we rely on:

- **Standard Contractual Clauses** (EU 2021/914) for EEA → US
- **UK International Data Transfer Addendum** for UK → US
- **Swiss-specific addendum** for CH → US
- Plus **supplementary measures**: encryption-at-rest, encryption-in-
  transit, no plaintext PHI access by NexusAI personnel without
  customer-specific authorization

A Transfer Impact Assessment (TIA) is on file for each transfer.

---

## 7. Retention

| Data category | Retention period |
|---|---|
| PHI on devices | per customer's retention policy under the BAA |
| Audit log (NexusAI side, no PHI) | ≥ 6 years (HIPAA §164.530(j)(2)) |
| FDA Design History File records | ≥ 10 years (21 CFR 820.30(j)) |
| Support-ticket data | 3 years (extendable for active legal matters) |
| Aggregated telemetry | indefinite (no personal data after aggregation) |
| Vulnerability-disclosure correspondence | 7 years from advisory close |

Erasure is honored within the constraints in §8.

---

## 8. Your rights

You have the following rights, subject to applicable law and the
constraints noted (see `DSR_HANDLING.md` for the operational procedure):

| Right | (US — HIPAA) | (EU/UK — GDPR) |
|---|---|---|
| Access your data | §164.524 — 30 days, extendable +30 with notice | Art. 15 — 30 days, extendable +60 with notice |
| Correct inaccurate data | §164.526 | Art. 16 |
| Delete (with carve-outs for retention obligations) | not a HIPAA right per se; honored where law permits | Art. 17 |
| Receive your data in portable format | not a HIPAA right; partially via 21st Century Cures Act information-blocking provisions | Art. 20 |
| Restrict processing | §164.522(a) | Art. 18 |
| Object to processing | not a HIPAA right; some §164.522 overlap | Art. 21 |
| Not be subject to solely-automated decisions with legal/significant effect | not a HIPAA right per se | Art. 22 |
| Withdraw consent (where consent is the basis) | when authorization given, may revoke per §164.508 | Art. 7(3) |
| Lodge a complaint | OCR (`hhs.gov/ocr`) | your supervisory authority — list at `edpb.europa.eu/about-edpb/about-edpb/members_en` |

In most NexusAI deployments, **rights requests should first be directed
to the customer covered entity / controller**, who holds the direct
relationship with the data subject. We support customers in
fulfilling these requests within their contractual SLAs.

When NexusAI is the direct controller (e.g., for our service-account
data, our security-disclosure correspondents), requests can be sent to
`privacy@nexusai.example`.

---

## 9. How to contact us

- **Privacy questions:** `privacy@nexusai.example`
- **Data Protection Officer (EU/UK):** `dpo@nexusai.example`
  *(placeholder until DPO is appointed during SP-1)*
- **EU representative (Art. 27):** `<TBD-during-SP1>`
- **UK representative:** `<TBD-during-SP1>`
- **Security:** `security@nexusai.example` (see VDP-001)
- **Postal address:** `<address-on-incorporation>`

If you are not satisfied with our response, you may lodge a complaint
with your data protection authority (see §8).

---

## 10. Cookies and similar technologies

NexusAI OS itself runs on dedicated medical-device hardware and does
**not** set cookies. NexusAI's marketing and customer-portal websites
(when operational) will publish a separate cookies notice covering only
those web properties.

---

## 11. Updates to this notice

We update this notice when:

- Our processing practices materially change
- Regulatory requirements change
- New jurisdictions are added

Material changes are communicated:

- To **customers** under the DPA / BAA per the contractual notice terms
  (typically 30-day prior notice)
- To **direct data subjects** by email where we have an active
  relationship
- Publicly via the changelog at the bottom of this notice

---

## 12. Changelog

- `<YYYY-MM-DD>` — Initial publication.
