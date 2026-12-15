# Log Retention Policy

**UCF Control:** LOG-005.

**Frameworks:** HIPAA §164.530(j)(2), SOC2 CC7.2, ISO 13485 §4.2.5,
IEC 62304 §8.2 (design history file), FDA 21 CFR §820.180,
ISO 27001 A.5.33 + A.8.15 + A.8.16.

## 1. Retention floors

| Source | Floor | Authority |
|---|---|---|
| Audit log (HIPAA-relevant) | ≥ 6 years from creation OR last effect, whichever is later | HIPAA §164.530(j)(2) |
| System / application log | ≥ 3 years | SOC2 CC7.2 |
| Build / CI / artifact log | ≥ 10 years (design history file) | IEC 62304 §8.2 + 21 CFR §820.180 |
| Quality-system records | ≥ 2 years after end-of-life of the device | ISO 13485 §4.2.5 |
| Network / firewall log | ≥ 1 year (12 months active) | ISO 27001 A.8.16 |
| Incident-response artifacts | ≥ 6 years (HIPAA breach analysis) | HIPAA §164.530(j)(2) |

The **effective retention** for any given log is the maximum of all
applicable floors. For a HIPAA audit-log entry that also forms part of the
design history (e.g., crypto-module evidence), the 10-year floor wins.

## 2. Per log-type matrix

| Log type | Hot (online, fast) | Warm (online, slow) | Cold (object-store) | Archive (object-lock) |
|---|---|---|---|---|
| Audit log | 90 d | 1 y | 6 y | retained to 10 y |
| System log | 30 d | 6 mo | 3 y | — |
| Application log | 30 d | 6 mo | 3 y | — |
| Network log | 30 d | 6 mo | 1 y | — |
| Build / CI log | 90 d | 1 y | 5 y | retained to 10 y |
| Quality-system records | 1 y | 5 y | 10 y | EOL + 2 y |
| Incident-response artifacts | 1 y | 5 y | 6 y | — |

Tier transitions are automatic, driven by the cloud-provider object-store
lifecycle policy. The lifecycle-config XML / JSON is stored alongside the
infra-as-code at `infra/storage/log-lifecycle.{tf,yaml}` (planned in SP-1).

## 3. Storage tiers

- **Hot** — searchable in the SIEM at sub-second latency.
- **Warm** — searchable in the SIEM with ≤30s query latency, lower-cost
  storage.
- **Cold** — object store; queries via on-demand restore (hours).
- **Archive** — object store with object-lock + WORM legal-hold support;
  queries via formal restore procedure (≥24h).

## 4. Encryption

- **Hot + warm**: HMAC-SHA256 chained per-record (LOG-003) for tamper
  evidence. SIEM transport is TLS 1.3 mutual-auth.
- **Cold + archive**: AES-256-GCM via the cloud-provider KMS, keys rotated
  annually. The KMS key alias is bound to the resource via IAM policy that
  forbids key deletion within the retention window.
- **Customer-egressed copies**: customers MAY retain their own copies under
  their own KMS; NexusAI's responsibility ends at hand-off.

## 5. Access controls

- **Default**: read-only via the SIEM, RBAC-gated, indexed only by the
  cardinality-bounded labels listed in `log_shipper.py`.
- **Break-glass**: emergency direct-store access requires two approvers
  (security on-call + privacy officer); approval is logged as
  `action=BreakGlassRead` in the audit log; access is time-bounded ≤ 4 h.
- **Auditor role**: external auditors get scoped read for the engagement
  window via the `Auditor` role (planned, see UCF AC-003).

## 6. Deletion procedure

End-of-retention deletion is **cryptographic erasure** — destroy the data-
encryption-key for that retention bucket. Steps:

1. Confirm no legal hold applies.
2. Take a deletion-request audit-log entry: `action=ScheduledDeletion`,
   `resource=<bucket>`.
3. Issue KMS `ScheduleKeyDeletion` with the minimum 7-day window required
   by the cloud provider.
4. After expiry, take a confirmation audit-log entry:
   `action=DeletionConfirmed`.
5. Update `docs/compliance/RETENTION_LEDGER.md` (planned) with the
   bucket id + deletion timestamp.

Cryptographic erasure is preferred over byte-level overwrite because it is
verifiable, auditable, and atomic.

## 7. Legal hold

A legal hold OVERRIDES the deletion procedure. Procedure:

1. Legal counsel issues a hold notice naming the data scope, custodian, and
   matter id.
2. Security engineering applies an object-lock retention extension on
   the affected buckets and disables the lifecycle rule.
3. The hold is recorded in `docs/compliance/LEGAL_HOLDS.md` (planned).
4. Hold release requires written counsel approval; procedure mirrors §6
   from step 2 onward.

## 8. Customer obligations

When the SP-7 inheritance API lands (UCF EVD-002), customers MAY pull
evidence packs and derivative logs into their own retention systems.
Customers retain those derivative copies under their own retention policies;
NexusAI's responsibility is bounded to the on-device + NexusAI-cloud copy.

## 9. Verification

A **quarterly retrieval drill** verifies that:

- A randomly selected cold-tier object can be restored within its SLA.
- A randomly selected archive object can be restored within its SLA.
- Hash-chain integrity (LOG-003) is preserved across the
  hot → warm → cold transition.

Drill results are recorded under `docs/compliance/audit_evidence/retrieval-
drills/<YYYY-Qn>.md` (planned). A failed drill triggers a P2 incident.

## 10. Review

This policy is reviewed at every ISMS management review (annually at
minimum). The CI workflow `.github/workflows/log-retention-check.yml` warns
when this document has not been touched in >365 days.

## 11. Cross-references

- `docs/compliance/SIEM_ALERT_RULES.md` — the alerting layer this retention
  policy backs.
- `docs/compliance/UCF.md` — full UCF control library (LOG-001..LOG-005).
- `docs/compliance/RISK_REGISTER.md` — R-22 log-tampering, R-23 audit-loss.
- `tools/compliance/log_shipper.py` — reference shipper for the SIEM ingest
  pipeline.
