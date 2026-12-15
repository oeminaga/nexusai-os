# Anomaly Resolution Log

**UCF control:** ANOM-001
**Standard:** IEC 62304:2006+A1:2015 §6.2 + §9 (Software problem resolution).
**Cross-references:** ISO 14971 risk file (`docs/compliance/RISK_REGISTER.md`,
`docs/compliance/RISK_TREATMENT_PLAN.md`), FDA postmarket cybersecurity
guidance (2016), IEC 81001-5-1 §9.5 (problem resolution), ISO 13485:2016
§8.5.2 (corrective action) + §8.5.3 (preventive action), FDA premarket
cybersecurity guidance §VI.B.

---

## 1. Purpose

Track every defect — bug, crash, security finding, fuzzer crash, post-market
complaint, vulnerability disclosure, internal-test escape — through:

1. Identification
2. Triage (severity + safety-class assignment)
3. Root-cause analysis
4. Resolution (code, config, doc, or process change)
5. Verification (regression test must exist before close)
6. Traceability to software requirement(s) and ISO 14971 risk-control
   measure(s)
7. Per-release export for auditors and regulators

This document is the **policy and structure**; the per-release CSV/JSON
export is the **evidence artifact**.

---

## 2. Scope

In scope:

- All NexusAI OS kernel code (`src/`)
- MicroPython port + bridge (`micropython_port/`, `third_party/micropython*`)
- Build, signing, OTA, and release tooling
- Compliance tooling that emits regulated evidence
  (`tools/compliance/*`, `docs/compliance/*` generators)
- Customer-facing post-market complaints

Out of scope:

- Upstream crate vulnerabilities — tracked separately in `cargo audit`
  output and SBOM (cross-reference to anomaly only when the crate is in our
  trusted-dependency list and the issue affects deployed binaries)
- Third-party services we integrate with but do not ship

---

## 3. Backing system

The repo's **GitHub Issues** (or equivalent issue tracker once on remote) is
the authoritative store. This document is the per-release export consumed
by auditors.

### 3.1 Mandatory issue labels

| Label namespace | Required values |
|---|---|
| `compliance/anomaly` | applied to every defect that enters the log |
| `severity/{critical,high,medium,low}` | per FDA + internal SLA |
| `iec62304/class-{a,b,c}` | software-safety classification of affected component |
| `risk/<R-XX>` | link to risk register entry if patient-safety-relevant (multiple allowed) |
| `ucf/<UCF-ID>` | link to UCF control(s) the defect affects |
| `release/<vX.Y.Z>` | applied at fix time; identifies fixed-in release |

### 3.2 Mandatory issue templates

Issue templates live at `.github/ISSUE_TEMPLATE/anomaly.yml` (planned
follow-up, tracked in SP-3). Templates enforce the per-anomaly required
fields below.

---

## 4. Per-anomaly required fields

| Field | Source / format |
|---|---|
| ID | issue tracker auto-assigned (e.g., `#1234`) |
| Title | one-line problem statement |
| Reporter | who/how detected (internal test, fuzz, customer, post-market, VDP) |
| Reported-at | ISO-8601 timestamp |
| Affected components | files / modules / UCF controls |
| Severity | critical / high / medium / low; CVSS v3.1 vector + score if security |
| Software safety class | IEC 62304 class A / B / C of affected component |
| Patient-safety pathway | yes / no; if yes, link to ISO 14971 hazard ID |
| PHI exposure | yes / no; if yes, triggers HIPAA breach assessment (see PMS-001) |
| Root cause | technical cause; "5-whys" analysis (≥3 levels of "why") |
| Resolution | code fix (commit SHA), config change, doc update — list all artifacts |
| Regression test | test path + name; **must exist before close** |
| Traceability | link to software requirement(s) the defect violated |
| Verification | who verified the fix; verification date; verification method |
| Released in | release tag + date when fix shipped |
| Customer-notification needed | yes / no; if yes, link to advisory / NPP update |

### 4.1 "5-whys" expectation

Root-cause narrative must traverse at least three layers of "why" — the
proximate code defect is rarely the only finding. Examples of higher-layer
causes that should appear in the log:

- Missing test category (e.g., "no fuzzer for X input parser")
- Missing static analysis lint
- Missing review checklist item
- Missing requirement / under-specified contract
- Missing training or skill gap
- Process gap (e.g., release-checklist did not include verification step)

Each higher-layer cause that recurs across multiple anomalies should
generate a **preventive action** (ISO 13485 §8.5.3) tracked in its own
issue with label `compliance/preventive-action`.

---

## 5. SLA per severity

Calendar days from **triage** (not from report).

| Severity | Initial response | Patch deployed |
|---|:-:|:-:|
| Critical | 1 day | 7 days |
| High | 3 days | 30 days |
| Medium | 7 days | 90 days |
| Low | 30 days | next release |

### 5.1 Severity definitions

- **Critical** — patient-safety risk **OR** active exploitation **OR**
  PHI exposure **OR** loss of integrity for a regulated record.
- **High** — security vulnerability with realistic exploit path; data-loss
  or data-corruption defect that does not affect patient safety; failure
  of a documented safety-related control.
- **Medium** — functional defect that violates a requirement but has a
  practical workaround; security finding with limited impact or high
  attacker-effort.
- **Low** — cosmetic, documentation, or non-functional defect; security
  hardening recommendations without a known concrete impact.

### 5.2 Triage timing

Triage decision (severity + safety class + assignment) must occur within:

- 4 business hours for any report flagged "patient safety" or "PHI"
- 1 business day for security reports (see VDP-001)
- 5 business days for general defects

---

## 6. Per-release export

Generated via `tools/compliance/anomaly_log_export.py` (planned
follow-up; tracked as part of SP-3 evidence emission).

Export format:

- **CSV** with one row per anomaly, columns matching §4 above plus
  `closed_at` timestamp and `release_signoff_by` (engineering manager).
- **JSON** mirror with the same fields, suitable for ingestion into a
  GRC tool.
- **HTML** human-readable summary appended to the release notes.

Auditors receive the per-release export bundled with the signed release
artifact under `release/<vX.Y.Z>/anomaly_log.csv`.

### 6.1 Export integrity

The exported CSV is hashed (SHA-256) and the hash is included in the
release manifest. Tampering with the per-release log after release would
require a new release.

---

## 7. Open vs closed accounting

| State | Release-blocking? | Sign-off required |
|---|:-:|---|
| Open `severity/critical` | **YES — release MUST NOT ship** | (none — must close) |
| Open `severity/high` | **YES** unless waived | CISO + regulatory written acceptance, recorded in release notes |
| Open `severity/medium` | No | engineering-manager review, listed in release notes |
| Open `severity/low` | No | listed in release notes |

### 7.1 Waivers

A waiver for an open `severity/high` anomaly must include:

- Written justification (compensating control, mitigation in place)
- Time-bounded fix commitment (next release at the latest)
- CISO + regulatory sign-off
- Mirror entry in `docs/compliance/RISK_TREATMENT_PLAN.md` if patient-
  safety-relevant

---

## 8. Cross-reference traceability matrix

Every anomaly that maps to a software requirement is reflected in
`docs/compliance/IEC62304_TRACEABILITY.csv` (auto-generated by
`tools/compliance/ucf_export.py`).

Every anomaly with `risk/<R-XX>` label updates the risk register entry's
**effectiveness-of-control** evidence column at next release.

---

## 9. Retention

Anomaly records are retained for the longer of:

- 10 years from the date of the affected release (FDA QSR design history
  file requirement, 21 CFR 820.30(j))
- The duration of regulatory record retention required by the customer's
  jurisdiction (e.g., EU MDR 10 years, EU IVDR 10 years, longer for
  implantables)

---

## 10. Example anomaly (real)

The following is a real, fully-filled example based on the Group G
`from_utf8_unchecked` regression closure in commit `c9b433c`.

| Field | Value |
|---|---|
| ID | `#G-007` (internal Group G tracker — would be GitHub issue once on remote) |
| Title | Unsafe `from_utf8_unchecked` in WiFi SSID + audit-resource paths can construct invalid UTF-8 strings from network input |
| Reporter | Internal security review (Group G hardening pass) |
| Reported-at | 2026-03-14 |
| Affected components | `src/kernel/net/wifi.rs`, `src/kernel/audit.rs`, multiple FFI sites |
| Severity | high — `CVSS:3.1/AV:A/AC:L/PR:N/UI:N/S:C/C:L/I:H/A:L` (network-adjacent input flows into a `&str` that is later HMAC-keyed; downstream cryptographic-context corruption possible if attacker-controlled bytes pass through) |
| Software safety class | B (component is not directly patient-affecting, but feeds audit trail used for regulatory evidence) |
| Patient-safety pathway | no |
| PHI exposure | no (audit log was already designed to never carry PHI bytes — see `data_hash` field) |
| Root cause | Original WiFi SSID parser used `from_utf8_unchecked` to avoid an allocation; assumed scan-result bytes were valid UTF-8. **Why 1**: assumption was undocumented. **Why 2**: no fuzzing harness covered SSID parsing. **Why 3**: original FFI design did not separate trusted vs untrusted byte sources at the type level. |
| Resolution | Replaced all `from_utf8_unchecked` call sites with safe `from_utf8` → `Result<&str, _>`; WiFi SSID scan now uses bounded 64-byte read with explicit length validation; audit-resource string is now selected from a 13-entry whitelist (no caller-supplied bytes). Commit `c9b433c`. |
| Regression test | `tests/kernel_unit_tests.rs::wifi_ssid_invalid_utf8_rejected` + `tests/kernel_unit_tests.rs::audit_resource_whitelist_enforced` |
| Traceability | requirement `REQ-SEC-014` (no unsafe UTF-8 construction from untrusted input); UCF control `UCF-CRYPTO-INPUT-VALIDATION` |
| Verification | Verified by security-engineering reviewer on 2026-03-14; method = code review + green regression suite + targeted negative tests with crafted invalid-UTF-8 SSIDs |
| Released in | (will appear in v0.next-release notes) |
| Customer-notification needed | no — pre-release finding, no field deployments affected |

This example is also reflected as a **preventive action** entry: "Add
fuzzing harness for all parsers that accept network bytes" — because the
"why 2" finding (no fuzzer) is a recurring pattern across Groups F–I.
