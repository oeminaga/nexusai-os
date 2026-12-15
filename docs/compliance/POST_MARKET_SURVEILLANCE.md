# Post-Market Surveillance Plan

**UCF control:** PMS-001
**Standard alignment:**

- ISO 14971:2019 §10 (Production and post-production activities)
- IEC 81001-5-1:2021 §9 (Health software activities in operation)
- FDA premarket cybersecurity guidance (2023) §VII (Postmarket considerations)
- FDA postmarket management of cybersecurity in medical devices (2016)
- ISO 13485:2016 §8.2.1 (Feedback) + §8.5.1 (General improvement)
- 21 CFR 803 (Medical Device Reporting)
- 21 CFR 806 (Medical Device Corrections and Removals)
- 45 CFR 164 Subpart D (HIPAA Breach Notification)

---

## 1. Purpose

Monitor every deployed instance of NexusAI OS for:

- **Safety signals** — patient-affecting defects, near-misses, hazardous
  situations
- **Security signals** — vulnerabilities (internal or disclosed),
  third-party CVEs against pinned dependencies, exploitation indicators
- **Performance signals** — degradation, telemetry anomalies, customer
  complaints

…and **feed those signals back** into the next release via the anomaly
log (see ANOM-001) and the risk file (see RISK_REGISTER, RISK_TREATMENT_PLAN).

This plan describes who does what, on what cadence, and what the
decision criteria are for regulatory notifications.

---

## 2. Scope

- All deployed instances of NexusAI OS, regardless of customer or
  jurisdiction
- All customer-facing components: kernel, MicroPython runtime, OTA
  delivery infrastructure, signing infrastructure
- All published artifacts (signed releases, container images,
  deployment scripts)

Out of scope:

- Customer-side infrastructure that NexusAI does not control (their
  network, their workstation OS)
- Pure development tooling that does not ship to customers

---

## 3. Inputs

| Input source | Channel | Cadence |
|---|---|---|
| Customer complaints (clinical) | support intake (planned: portal + email) | continuous; weekly review |
| Customer complaints (technical) | support intake | continuous; weekly review |
| Vulnerability disclosures | `security@nexusai.example` + GitHub Security Advisories (see VDP-001) | continuous; SLA-driven |
| Telemetry / health checks | device-side `health_report` exporter (planned, SP-3) | streaming; daily summary |
| Third-party CVE feeds | RustSec advisory DB, OSV.dev, CVE.org | daily automated triage |
| Pinned-crate version monitor | `cargo audit` against committed `Cargo.lock` | daily CI run |
| Dependency end-of-life | upstream release notes, OSV maintenance flags | monthly |
| Regulatory bulletins | FDA medical device safety communications, ICS-CERT, ENISA | weekly digest |
| Internal field reports | engineering, customer-success Slack channels | continuous; weekly review |

### 3.1 SBOM-driven CVE matching

The release manifest includes a CycloneDX SBOM. Daily automation matches
the SBOM against:

- RustSec advisory DB
- OSV.dev (multi-ecosystem)
- CVE.org

Any match generates an anomaly with severity computed from CVSS + impact
assessment (see §6).

---

## 4. Cadence

| Activity | Cadence | Owner |
|---|---|---|
| CVE feed ingestion + SBOM match | daily, automated | security-engineering |
| Customer complaint queue review | weekly | support lead + security-engineering rep |
| Telemetry anomaly review | weekly | platform-engineering |
| Consolidated PMS report | monthly | regulatory-affairs |
| Executive summary | quarterly | CISO + regulatory-affairs |
| PMS plan review (this document) | annual or on regulatory change | regulatory-affairs |

### 4.1 Out-of-band escalation

Any of the following triggers immediate escalation regardless of cadence:

- Confirmed active exploitation
- Patient harm or near-miss reported by a customer
- PHI exposure (actual or suspected)
- CVSS ≥ 9.0 in a deployed component
- Regulator inquiry

Escalation path: on-call security engineer → CISO → regulatory-affairs.

---

## 5. Roles

| Role | Responsibilities |
|---|---|
| Security-engineering | Owns CVE / SBOM ingestion, vulnerability triage, technical impact assessment, advisory drafting |
| Regulatory-affairs | Owns FDA / OCR / EU competent-authority notification decisions, complaint-handling per ISO 13485 §8.2.1, MDR / Vigilance reporting |
| CISO | Owns escalation, severity arbitration, advisory publication sign-off |
| Customer success / support | Owns intake, identity verification on customer-side reporters, response delivery |
| Engineering managers | Own anomaly-log SLA per ANOM-001 once a defect is assigned |
| DPO (when org bootstrapped) | Owns GDPR Art. 33/34 notification decisions |

Until the org is bootstrapped, these roles are concentrated in the
project maintainer; the separation is documented here so the
organizational structure is in place when staffing scales.

---

## 6. Decision criteria — issue a security advisory

A NexusAI security advisory is issued when **any** of the following is
true:

- CVSS v3.1 base score ≥ 7.0 against a deployed configuration
- Patient-safety pathway is affected (any score)
- Active exploitation has been observed
- The vulnerability requires customer action (patch, configuration
  change, decommission)
- Compensating control needs customer awareness even if a patch is not
  required immediately

All advisories follow the CVE / coordinated-vulnerability-disclosure
process described in VDP-001:

1. CVE ID requested via MITRE (until NexusAI is a CNA)
2. Patch developed and tested per anomaly-log SLA (see ANOM-001 §5)
3. Customer pre-notification at least 72 hours before public disclosure
   (longer for hardware-coordinated issues)
4. Public advisory published in `docs/compliance/advisories/<CVE-ID>.md`
   and via GitHub Security Advisory

---

## 7. Decision criteria — FDA reporting

### 7.1 Medical Device Reports — 21 CFR 803

A Medical Device Report is filed when:

- Death or serious injury **caused or contributed to** by the device
- Malfunction that **would be likely to cause or contribute to** death
  or serious injury if the malfunction recurred

Filing window: **30 calendar days** from awareness; **5 working days**
if the event requires remedial action to prevent unreasonable risk of
substantial harm to public health.

### 7.2 Corrections and Removals — 21 CFR 806

A 21 CFR 806 report is filed for:

- Any correction or removal undertaken to reduce a risk to health, **or**
- Any correction or removal undertaken to remedy a violation of the FD&C
  Act caused by the device that may present a risk to health

Filing window: **10 working days** of initiating the correction /
removal.

### 7.3 Postmarket cybersecurity (FDA 2016 guidance)

Cybersecurity vulnerabilities are evaluated for "controlled" vs
"uncontrolled" risk:

- **Controlled** — acceptable residual risk; routine update cycle
- **Uncontrolled** — unacceptable residual risk; treated as a §806
  correction; ongoing communication with FDA expected

A vulnerability with potential for patient harm is treated as
uncontrolled until a patch ships and customer uptake is verified.

### 7.4 Postmarket order — §522

A §522 postmarket order is a regulator-initiated study; this section
documents the trigger criteria so we can prepare proactively:

- Failure mode identified that could affect a large population of
  deployed devices
- Long-term performance data needed to confirm risk-control adequacy

---

## 8. HIPAA breach notification

Separate flow from FDA reporting. Per 45 CFR 164 Subpart D:

| Trigger | Action | Window |
|---|---|---|
| Discovery of breach affecting < 500 individuals | Notify each affected individual; log to OCR annually | 60 days to individuals; OCR within 60 days of end of calendar year |
| Discovery of breach affecting ≥ 500 individuals | Notify individuals + OCR + prominent media | 60 days; OCR + media without unreasonable delay (in practice immediate) |
| Discovery (any size) | Notify covered entity if NexusAI is operating as business associate | 60 days from discovery; faster per BAA |

### 8.1 Discovery clock

"Discovery" = first day breach is known or, by exercising reasonable
diligence, would have been known to NexusAI. The clock does **not**
reset on internal escalation.

### 8.2 Risk-of-harm assessment

A four-factor risk-of-harm assessment determines whether an incident
constitutes a breach (vs an incident with low probability of compromise
that does not require notification):

1. Nature and extent of PHI involved
2. Unauthorized recipient
3. Whether PHI was actually acquired or viewed
4. Extent to which risk has been mitigated

A documented assessment is required to *not* notify; default is to
notify.

### 8.3 GDPR equivalent

Where personal data of EU/UK data subjects is involved, GDPR Art. 33
notification to the supervisory authority within **72 hours** runs in
parallel. The DPIA (PRIV-001) for the affected feature documents who
the supervisory authority is.

---

## 9. PMS report template

Each monthly consolidated PMS report contains:

1. **Reporting period** (start–end dates)
2. **Deployed-version inventory** — count of devices per release; EOL
   versions called out
3. **Complaints** — count by category; SLA compliance; any open critical
4. **CVEs surfaced via SBOM match** — list with action taken
5. **Internal findings** — anomalies opened during the period
6. **Advisories issued** — list with CVE IDs
7. **Regulatory decisions** — MDRs filed, 806 reports filed, breach
   notifications issued (or risk-of-harm assessments justifying no
   notification)
8. **Risk-file changes** — new hazards, residual-risk changes, control
   effectiveness changes
9. **Open critical/high** — list with mitigation status
10. **Trend analysis** — month-over-month, with any inflection points
    explained

Reports are stored at `docs/compliance/pms-reports/<YYYY-MM>.md`.

The quarterly executive summary aggregates three monthly reports plus
strategic posture (resourcing, training, regulator engagement).

---

## 10. Integration with anomaly log

Every PMS finding generates an entry in the anomaly log (ANOM-001):

- Source = `pms`
- Reporter = ingestion source (e.g., `cve.org`, `customer/<id>`)
- The anomaly inherits the SLA from §5 of ANOM-001

Conversely, every anomaly tagged `customer-impact` is included in the
next monthly PMS report, regardless of internal vs external reporter.

---

## 11. Audit trail

PMS reports + supporting evidence (CVE-feed snapshots, complaint
records with PHI redacted, decision rationales) are retained:

- **≥ 10 years** per FDA Quality System Regulation design history file
  requirements (21 CFR 820.30(j))
- Longer where required by customer jurisdiction or BAA terms

PMS-related access events are recorded in the kernel `AUDIT_LOG`
(see `src/kernel/audit.rs`) with `data_hash` only — never PHI bytes.

---

## 12. Plan review

This plan is reviewed:

- Annually
- Within 30 days of any regulatory change affecting medical-device
  postmarket obligations
- Within 30 days of any anomaly that exposes a gap in this plan

Each review iteration is recorded with reviewer, date, change summary,
and approver, in the document's git history (this file).
