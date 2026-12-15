# Unified Control Framework (UCF)

**Date:** 2026-05-06
**Version:** 0.1.0 (initial seed)
**Source of truth:** `docs/compliance/UCF_CONTROLS.yaml`
**Generated views (regenerate via `tools/compliance/ucf_export.py`, built in SP-3):**
- `COMPLIANCE_SOC2_CONTROLS.md`
- `COMPLIANCE_ISO27001_CONTROLS.md`
- `COMPLIANCE_ISO27701_CONTROLS.md`
- `COMPLIANCE_ISO13485_CONTROLS.md`
- `COMPLIANCE_IEC62304_CONTROLS.md`
- `COMPLIANCE_IEC81001-5-1_CONTROLS.md`
- `COMPLIANCE_HIPAA_CONTROLS.md`

## Why UCF

A control like "encryption at rest" satisfies SOC2 CC6.1, ISO 27001 A.8.24, ISO 27701 A.8.24, HIPAA
§164.312(a)(2)(iv), IEC 81001-5-1 §5.4.5, and FDA premarket guidance — all at once. Maintaining 7
parallel control libraries means writing, testing, and evidencing the same control 7 times. UCF
collapses this to a single record with a `frameworks` block listing every framework citation; the
per-framework views are generated, not hand-maintained.

## Control taxonomy

UCF organizes controls into **families** (prefix in the control ID):

| Family | Prefix | Purpose |
|---|---|---|
| Software Development Lifecycle | `SDLC-` | Source control, CI, signing, SBOM, scans |
| Access Control | `AC-` | Auth, MFA, RBAC, sessions, privileged access |
| Cryptography | `CR-` | Algorithms, key management, key wrap, FIPS |
| Random Number Generation | `RNG-` | Entropy, health monitors, DRBG |
| Boot & Platform Integrity | `BOOT-` | Verified boot, measured boot, attestation |
| Software Update | `UPD-` | Signed updates, A/B partitions, rollback, OTA |
| Logging & Audit | `LOG-` | Audit log structure, integrity, retention |
| Monitoring & Detection | `MON-` | SIEM shipper, alerting, anomaly detection |
| Network Security | `NET-` | mTLS, default-deny, segmentation |
| Data Protection | `DP-` | Encryption at rest/transit, key wrap, FDE |
| Sandboxing & Isolation | `SBX-` | Process isolation, capability sandbox, syscall filter |
| Vulnerability & Patch | `VUL-` | Scanning, disclosure, patching SLAs |
| Privacy | `PRIV-` | DPIA, data subject rights, retention, minimization |
| Software Lifecycle (medical) | `SLM-` | IEC 62304 work products, traceability |
| Software Classification | `CLASS-` | IEC 62304 Class B/C declaration |
| SOUP | `SOUP-` | Software of Unknown Provenance register |
| Risk Management | `RM-` | ISO 14971 risk file, threat modeling |
| Anomaly / Problem Resolution | `ANOM-` | Bug tracking, defect resolution log |
| Post-Market Surveillance | `PMS-` | Field monitoring, complaint handling |
| Vulnerability Disclosure | `VDP-` | Coordinated disclosure, advisories |
| Configuration Management | `CFG-` | Baseline configs, IaC, drift detection |
| Backup & Recovery | `BR-` | Backups, tested restore |
| Evidence Emission | `EVD-` | Continuous-control evidence API |
| Customer Inheritance | `INH-` | Customer-facing attestation generators |
| Fuzzing & Test Adequacy | `FUZZ-` | Continuous fuzzing of parsers, traceability |
| Supply Chain | `SC-` | SBOM, provenance, in-toto attestations |
| Threat Modeling | `THM-` | Per-release threat refresh |

## Control record schema

```yaml
- id: <FAMILY>-<NUM>
  title: <imperative — what this control achieves>
  family: <human-readable family name>
  type: preventive | detective | corrective
  owner: <team>
  description: |
    <prose: what the control does, and why it matters for medical device + enterprise compliance>
  frameworks:
    soc2: [<TSC ids — CC1.1 etc>]
    iso_27001: [<Annex A 2022 ids — A.5.1 etc>]
    iso_27701: [<Annex A ids>]
    iso_13485: [<clauses — 4.2.4 etc>]
    iec_62304: [<sections — 5.1.1 etc>]
    iso_14971: [<sections — 4 etc>]
    iec_81001_5_1: [<sections — 5.4.3 etc>]
    hipaa: [<§ 164.xxx>]
    nist_csf: [<categories — PR.AC-7 etc>]
    nist_sp_800_53: [<control ids — AC-2 etc>]   # opt-in; for federal customers
    fda_premarket: [<section refs from 2023 cybersecurity guidance>]
  implementation: |
    <prose; reference code paths file:line, doc paths>
  test_procedure: |
    <prose; how an auditor or internal tester verifies>
  evidence_artifact:
    - <path or system query that produces the artifact>
  frequency: continuous | daily | weekly | monthly | quarterly | annual | per-release
  automation_status: automated | semi-automated | manual | planned
  customer_inheritable: true | false   # SP-7 flag
  current_state:
    status: implemented | partial | gap | n/a
    notes: <one-line summary>
    references: [<file paths or doc paths>]
  remediation:
    sub_project: SP-0 | SP-2 | SP-3 | SP-4
    target_quarter: <YYYY-Q[1-4]>
    effort_pd: <person-days estimate>
    notes: <optional>
```

## Open compliance questions

Questions that block a business decision but not engineering work. Each one is
also a `gap` control in `UCF_CONTROLS.yaml`, so it appears in the generated views
until it is closed.

| Control | Question | Blocks | Recorded |
|---|---|---|---|
| `PRIV-003` | Does operating the certificate service (`server/certsvc`; public certificates, NexusAI CA/signer keys, hospital account data, never PHI or keys that open PHI) make NexusAI a HIPAA business associate of the hospitals, so that a BAA is required? Needs legal review. | **Selling** a hosted certsvc to a covered entity. Not building, testing or internal evaluation. | 2026-11-26 (Plan C Task 5) |

The certificate service itself maps to `AC-006` (tenant isolation, RBAC,
two-person approval — access control), `CR-008` (signer-only key custody,
offline root, hybrid bundle signing — key management) and `LOG-006` (per-tenant
hash-chained audit of every certificate and configuration change, CSV export —
change management and audit).

The board side of the certificate service — the online trust-bundle check-in
over pinned mTLS and renewed identity adoption (Plan D, 2026-11-26) — maps to
`CR-009` (QEMU-verified, board gate G6 pending).

Board-side zero-trust client policy from the signed trust bundle (2026-12-01;
QEMU/host only, board-unverified) maps to `AC-007` (client authorization,
NIST SP 800-207 policy decision/enforcement split) and `CR-010` (revocation
propagation to the listeners). Guide `docs/security/ZERO_TRUST_USAGE.md`.

## Cross-walk indices

The cross-walk views (e.g., "all SOC2 CC6 controls") are generated by `tools/compliance/ucf_export.py`
(planned in SP-3). The tool produces:

1. Per-framework Markdown files mirroring auditor expectations.
2. ISO 27001 Statement of Applicability (`docs/compliance/ISO27001_SOA.md`).
3. SOC2 control matrix (`docs/compliance/SOC2_CONTROL_MATRIX.csv`) for sharing with audit firms.
4. IEC 62304 traceability matrix (`docs/compliance/IEC62304_TRACEABILITY.csv`) linking
   requirements ↔ design ↔ implementation ↔ test ↔ residual risk.
5. Customer-inheritance pack (controls flagged `customer_inheritable: true`) for SP-7.

## Counting controls

The seed `UCF_CONTROLS.yaml` contains **41 controls** at v0.1.0. Industry baseline for an org going
through SOC2 + ISO 27001 + medical device standards together is **120–180 controls**. The seed is
the critical-path subset — enough to drive SP-0 and SP-2 implementation and to expose every "gap"
and "partial" control. The catalog will grow to full coverage during SP-2 / SP-3 / SP-4.

## How to use UCF when implementing a control

1. Find the UCF id (e.g., `AC-002`).
2. Read `current_state` to understand what's there today.
3. Read `implementation` to understand what "done" looks like.
4. Read `evidence_artifact` to understand what file/query/log proves the control runs.
5. Implement the control. Update the YAML's `current_state.status` to `partial` or `implemented`.
6. Commit (under git, after SP-0 lands) with the change to YAML so the per-framework views regenerate.

## How to add a new control

1. Pick a family prefix (or add one to the taxonomy in this file).
2. Pick the next free number in that family (`grep -E '^- id: AC-' UCF_CONTROLS.yaml`).
3. Author the record per schema.
4. Run `tools/compliance/ucf_export.py --check` to verify cross-walk integrity.
5. Commit YAML + regenerated views together.

## How to retire a control

Rather than delete (it breaks references in evidence packs): set `current_state.status: n/a`, add
`retirement` block with date and rationale, leave the record. Audit history matters for SOC2 Type 2
observation windows.
