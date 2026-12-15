# SIEM Alert-Rule Library

**UCF Controls:** MON-001 (continuous monitoring), LOG-001 (centralised logging),
LOG-003 (audit-log integrity).

**Frameworks:** SOC2 CC7.2 + CC7.3, ISO 27001 A.8.15 + A.8.16, HIPAA
§164.308(a)(1)(ii)(D), IEC 81001-5-1 §9.5, NIST SP 800-92.

## 1. Purpose

This document is the **canonical alert-rule library** that any SIEM deployment
of NexusAI OS log streams uses. It is SIEM-agnostic: every rule is expressed as
a logical predicate plus a concrete query in four common SIEM dialects
(Elastic ECS DSL, Splunk SPL, Loki LogQL, OpenSearch SQL). Hospital deployments
on Splunk Enterprise Security, security teams on Elastic, and Grafana-Cloud
shops on Loki can all adopt the same library without translation work in the
field.

The rules cover the audit log emitted by `src/kernel/audit.rs`, the system log
emitted by `src/kernel/logging.rs`, and module-specific events from `crypto`,
`rbac`, `fhir`, `hl7`, `webhook`, `ota`, and the MicroPython sandbox.

## 2. Log streams + schema

### 2.1 Audit log (`src/kernel/audit.rs`)

```jsonc
{
  "timestamp": 1715000000,         // u64 unix seconds
  "user_id": 17,                   // u32 (registry-bound)
  "action": "DataRead",            // see AuditAction enum
  "resource": "patient_record",    // static resource-name set (see audit.rs callers)
  "result": "Success",             // Success | Failure | Denied
  "data_hash": "0xb1e5c7..."       // crc32 of payload (NEVER PHI)
}
```

`timestamp` in exported entries is `audit::current_tick()` — a per-boot event counter, not wall-clock time. The persisted v2 chain record carries a wall-clock stamp with a TimeQuality flag (TIME-001, 2026-09-29), but exported views do not yet (AUDIT workstream); SIEM correlation must use the shipper's receive time until they do.

The category is implied by `action`. Shippers (e.g.
`tools/compliance/log_shipper.py`) can infer a `category` label of `auth`,
`authz`, `crypto`, `data`, `network`, etc., from the action.

### 2.2 System log

Emitted by `kernel::logging` (`src/kernel/logging.rs`) as one text line per
event — there are no severity levels, no JSON and no thread/correlation ids
(audit-logging-observability-21):

    audit tick=<n> seq=<n> cat=<system|auth|network|security|audit> actor=<a> action=<x> target=<t> outcome=<info|success|failure|denied> reason=<r> prev=<16 hex> mac=<16 hex>

`mac` is FNV-1a over a compile-time key, not a cryptographic MAC
(audit-logging-observability-07); since TIME-001 it also covers `utc=` and
`tq=` wall-clock fields that the printed line omits. Lines are queued and
flushed to `/var/logging.log` from the main loop; a panic line is not
guaranteed to reach storage (audit-logging-observability-v06).

### 2.3 Module-specific signals

- **crypto**: key-rotation events, RNG health-monitor state changes.
- **rbac**: role assign/revoke, permission denials.
- **ffi (`python.rs`)**: sandbox boundary crossings, denied permission lookups.
- **net**: connection establish/close, TLS handshake outcomes, certificate
  validation results.
- **medimg / fhir / hl7**: parse error counts, schema-violation counts.
- **ota**: install attempts, signature-verification outcomes,
  A/B rollback triggers.

All module signals reach the SIEM as either audit-log entries (when the event
is HIPAA-relevant) or system-log entries (when operational only).

## 3. Alert categories

Severity levels: **P1** = page on-call now, **P2** = page within 1 hour,
**P3** = ticket within next business day, **P4** = dashboard only.

### 3.1 AUTH (authentication)

| ID | Severity | Rule |
|---|---|---|
| AUTH-001 | P2 | Failed-login burst: ≥5 `action=AuthFailure` entries for the same `user_id` in 5 minutes |
| AUTH-002 | P2 | MFA challenge failure rate >25% over 15 minutes (org-wide) |
| AUTH-003 | P3 | Off-hours admin login: `role=Admin` `action=AuthSuccess` outside 06:00–22:00 device-local |
| AUTH-004 | P1 | New admin session from never-seen source IP |
| AUTH-005 | P3 | `action=AuthSuccess` after ≥3 `action=AuthFailure` on the same `user_id` within 10 minutes |

### 3.2 AUTHZ (authorisation)

| ID | Severity | Rule |
|---|---|---|
| AUTHZ-001 | P2 | RBAC denial burst: ≥10 `Denied` `result` values from same `user_id` in 5 minutes |
| AUTHZ-002 | P1 | Role-change event: any `action=RoleChange` (Admin role granted) |
| AUTHZ-003 | P1 | Privilege escalation attempt: `action=RoleChange` or `action=CapabilityDeny` with result `Denied` |
| AUTHZ-004 | P3 | Service-account impersonation: human user_id calling a service-only API |

### 3.3 CRYPTO

| ID | Severity | Rule |
|---|---|---|
| CRYPTO-001 | P1 | Key export — **inactive (pending schema)**: no AuditAction exists for key export yet (KEYS / AUDIT workstreams) |
| CRYPTO-002 | P3 | Key rotation — **inactive (pending schema)**: no dedicated AuditAction exists |
| CRYPTO-003 | P1 | RNG health-monitor warning: `module=rng` + `level=warn` |
| CRYPTO-004 | P1 | AES-GCM nonce-reuse warning (impossible by design; alert if it ever fires) |
| CRYPTO-005 | P2 | Failed decryption rate >5/min (likely tampering or wrong-key deployment) |

### 3.4 AUDIT-INTEGRITY

| ID | Severity | Rule |
|---|---|---|
| AUDIT-001 | P1 | Audit log gap: missing entries for >5 minutes during scheduled hours |
| AUDIT-002 | P1 | Hash-chain verification failure (LOG-003 chain break detected by verifier) |
| AUDIT-003 | P2 | Audit-store offsite-ship failure: SIEM has not received entries from `device_id=X` for ≥30 minutes |

### 3.5 DATA (PHI movement)

| ID | Severity | Rule |
|---|---|---|
| DATA-001 | P1 | DLP egress block: `action=DataExport` `result=Denied` with PHI tag |
| DATA-002 | P2 | Bulk PHI export burst: ≥100 `DataRead` on `resource=patient_record` from same `user_id` in 10 min |
| DATA-003 | P1 | FFI access to PHI from new module: `module` not in seen-set + `resource=patient_record` |
| DATA-004 | P3 | Access to a deceased-patient record after retention window |

### 3.6 NETWORK

| ID | Severity | Rule |
|---|---|---|
| NET-001 | P1 | Outbound to non-allowlisted host (firewall denial) |
| NET-002 | P2 | TLS handshake failure burst: ≥5 failures to same SNI in 1 minute |
| NET-003 | P1 | Certificate-validation bypass attempt: any code path triggers the verify-skip warning (must be impossible in HIPAA mode) |
| NET-004 | P2 | DNS lookups for known-bad indicators (threat-intel feed) |

### 3.7 SUPPLY-CHAIN

| ID | Severity | Rule |
|---|---|---|
| SUP-001 | P2 | `cargo audit` nightly finding: any `RUSTSEC-*` advisory in the manifest |
| SUP-002 | P2 | OSV scanner finding: any vulnerability above `medium` |
| SUP-003 | P3 | Dependency-update PR opened on weekend (likely automated; review on Monday) |
| SUP-004 | P1 | Unsigned commit pushed to a release branch |

### 3.8 PATIENT-SAFETY (highest priority)

| ID | Severity | Rule |
|---|---|---|
| SAFE-001 | P1 | DICOM parse error: any `medimg` parse error with `result=Failure` in production |
| SAFE-002 | P1 | FHIR R4 schema violation in production (`fhir` module emits `level=error`) |
| SAFE-003 | P1 | HL7 v2.5.1 schema violation in production (`hl7` module emits `level=error`) |
| SAFE-004 | P1 | MicroPython sandbox-escape attempt: `python` emits `level=error` with category `sandbox` |
| SAFE-005 | P1 | Image-pipeline output corruption detected (hash mismatch on round-trip) |
| SAFE-006 | P1 | NPU DMA isolation violation: any `action=IommuFault` (`resource=npu_iommu_core<N>`, `data_hash` = faulting IOVA; result `Denied` = page fault, `Failure` = bus error). The NPU is quarantined until reboot (UCF SBX-002). Companion P2: `action=ConfigChange` on `resource=npu_iommu` with result `Failure` = isolation fell back to bypass (probe/enable/mapping failure or build kill switch; `data_hash` code in `src/drivers/rknpu/isolation.rs`). |
| SAFE-007 | P2 | NPU DMA isolation switched off by an operator: `action=ConfigChange` on `resource=npu_iommu` with `data_hash` = `0x02` (`iommu off`, applied at each core's next NPU job; `0x03` = back on). Also P2: `data_hash` low byte `0x07` (`0x07 \| core<<8`, result `Failure`) = IOMMU state lost on that core and re-armed — expected never; repeated re-arms are counted in `iommu status` (UCF SBX-002). |

### 3.9 AVAILABILITY

| ID | Severity | Rule |
|---|---|---|
| AVAIL-001 | P1 | Fault-caused reset (panic, fatal trap, watchdog): `action=SystemReset` with result `Failure`, emitted once at the next boot after the fault (FAULT, AVL-001; `data_hash` low byte = reset cause). There are no log severity levels to alert on. |
| AVAIL-002 | P1 | OOM event: kernel-side allocator failure |
| AVAIL-003 | P2 | Watchdog reset: `module=psci` + reset event |
| AVAIL-004 | P2 | Network interface down >5 minutes during scheduled hours |

### 3.10 UPDATE (OTA + A/B partition)

| ID | Severity | Rule |
|---|---|---|
| UPD-001 | P1 | OTA install failure: `module=ota` + `level=error` |
| UPD-002 | P1 | A/B rollback triggered (`ota` rollback event) |
| UPD-003 | P1 | Signature-verification failure on update payload |
| UPD-004 | P3 | OTA install completed (informational, but logged for fleet visibility) |

## 4. Per-rule format (one example per dialect)

This section shows one rule (AUTH-001 — failed-login burst) expressed in each
dialect, so a SIEM team can adopt the library regardless of stack.

### 4.1 Elastic ECS query DSL

```json
{
  "query": {
    "bool": {
      "filter": [
        { "term": { "event.category": "audit" } },
        { "term": { "event.action": "AuthFailure" } },
        { "term": { "event.outcome": "failure" } },
        { "range": { "@timestamp": { "gte": "now-5m" } } }
      ]
    }
  },
  "aggs": {
    "by_user": {
      "terms": { "field": "user.id" },
      "aggs": {
        "fail_count": { "value_count": { "field": "@timestamp" } },
        "fail_threshold": {
          "bucket_selector": {
            "buckets_path": { "n": "fail_count" },
            "script": "params.n >= 5"
          }
        }
      }
    }
  }
}
```

### 4.2 Splunk SPL

```spl
index=audit action=AuthFailure earliest=-5m
| stats count by user_id
| where count >= 5
```

### 4.3 Loki LogQL

```logql
sum by (user_id) (
  count_over_time(
    {category="audit", action="AuthFailure"} [5m]
  )
) >= 5
```

### 4.4 OpenSearch SQL

```sql
SELECT user_id, COUNT(*) AS fails
  FROM audit
 WHERE action = 'AuthFailure'
   AND result = 'Failure'
   AND `@timestamp` >= now() - INTERVAL 5 MINUTE
 GROUP BY user_id
HAVING COUNT(*) >= 5;
```

The remaining ~30 rules follow the same shape; per-rule queries live alongside
this doc in the SIEM-team's runbook (out-of-repo to keep this library
SIEM-neutral).

## 5. Severity → routing matrix

| Severity | PagerDuty | Slack `#sec-alerts` | Email security-on-call | Dashboard |
|---|:-:|:-:|:-:|:-:|
| P1 | yes (immediate) | yes | yes | yes |
| P2 | yes (defer 1h) | yes | no | yes |
| P3 | no | yes (low-noise channel) | no | yes |
| P4 | no | no | no | yes |

Routing is configured in the SIEM, not in the rule library, so the library
stays portable.

## 6. Alert tuning

- **Thresholds** are starting points; each deployment tunes against 30 days
  of baseline traffic before going live.
- **Dedup window** default 15 minutes per (rule, primary key) — e.g.,
  AUTH-001 dedup key is `user_id`.
- **Baseline-rate noise control** — for any rule whose true-positive rate
  drops below 5% over a 30-day window, the rule is reviewed at the next
  monthly tuning meeting (per ISO 27001 A.8.15 ongoing-review).

## 7. Suppression / maintenance windows

Suppression is configured in the SIEM. Standard channels:

- **Planned maintenance** — opened via change-request ticket; SIEM admin
  enters a time-bounded suppression keyed on `device_id` (or fleet tag) and
  rule-id family (e.g., `AVAIL-*`).
- **Per-rule maintenance** — SOC analyst tunes a noisy rule via PR to this
  document + corresponding SIEM-admin change. PR + change-ticket is the
  audit trail.
- **Emergency suppression** — security on-call may suppress for ≤4 hours;
  must open follow-up ticket within 24h. Suppressions are recorded in the SIEM's own audit trail; the device emits no suppression event.

Suppressions never apply to **CRYPTO-001**, **AUDIT-002**, **NET-003**,
**SAFE-001…SAFE-005**, **UPD-003** — these are patient-safety / integrity
gates and are exempt from suppression.

## 8. Testing

For each rule, the runbook documents how to fire a test event safely:

- **AUTH-001** — replay 5 dummy `action=AuthFailure` audit lines with
  `user_id=99999` (test user) into the SIEM ingest; verify the alert fires; clean up.
- **CRYPTO-001** — inactive until a key-export AuditAction exists (no test).
- **AVAIL-001** — on a fault-injection build (`FAULT_FEATURE=fault-injection`, QEMU: `make test-fault-response`) trigger a panic, let the watchdog reset the device and verify the `SystemReset` / `Failure` entry at the next boot fires the alert.
- **SAFE-001** — present a known-bad DICOM file (in `tests/fixtures`)
  to a staging-tier device; verify parse-error alert fires.

The shipper script supports a `--dry-run` flag (sketched in
`tools/compliance/log_shipper.py`) that prints what would be shipped without
actually pushing.

## 9. SLA

| Severity | Acknowledge | Initial response | Resolution target |
|---|---|---|---|
| P1 | 5 min | 15 min | 4 h (best-effort; some incidents take longer) |
| P2 | 30 min | 1 h | 1 business day |
| P3 | 4 h | 1 business day | 5 business days |
| P4 | next business day | 1 week | best-effort |

These match `docs/compliance/ANOMALY_LOG.md` SLA bands.

## 10. Compliance mapping

| Rule family | UCF controls | Risk(s) mitigated |
|---|---|---|
| AUTH-* | MON-001 + AC-001 + LOG-001 | R-12 credential compromise, R-15 brute-force |
| AUTHZ-* | MON-001 + AC-002 + LOG-001 | R-08 privilege escalation, R-09 lateral movement |
| CRYPTO-* | MON-001 + CR-001 + LOG-003 | R-04 key compromise, R-05 weak RNG |
| AUDIT-* | LOG-001 + LOG-003 + LOG-005 | R-22 log tampering, R-23 audit-loss |
| DATA-* | MON-001 + DP-002 + LOG-001 | R-01 PHI breach, R-02 bulk exfiltration |
| NET-* | MON-001 + NET-001 + CR-002 | R-13 C2 callback, R-14 supply-chain network |
| SUP-* | MON-001 + SDLC-005 + SDLC-006 | R-19 vulnerable dep, R-20 unsigned artifact |
| SAFE-* | MON-001 + RM-001 + IEC62304 | R-03 patient-harm event (HIGHEST priority) |
| AVAIL-* | MON-001 + AVAIL-001 | R-25 device unavailable during clinical use |
| UPD-* | MON-001 + SDLC-007 + SDLC-008 | R-21 malicious update, R-26 update-bricking |

Cross-references:
- `docs/compliance/UCF.md` — full UCF control library.
- `docs/compliance/RISK_REGISTER.md` — R-* risk numbering.
- `docs/compliance/LOG_RETENTION_POLICY.md` — how long these alerts and
  underlying logs are retained.
- `docs/compliance/EVIDENCE_FORMAT.md` — how rule-firing evidence is
  exported as part of EVD-001 evidence packs.
