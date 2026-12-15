# NexusAI OS — Cybersecurity Risk Register

**Date:** 2026-05-06
**Methodology:** ISO/IEC 27005:2022 + NIST SP 800-30 Rev. 1 + ISO 14971:2019 (patient-safety integration per IEC 81001-5-1 §4.6)
**Source of truth:** `docs/compliance/risks.yaml` — **this file is a generated view**
**Next scheduled review:** 2026-08-06

## Scoring

5×5 matrix. `inherent = likelihood × impact`. `residual` after current control effectiveness.

| Treatment threshold | Action |
|---|---|
| ≤ 6 | **Accept** — document, monitor at quarterly review |
| 7 – 12 | **Monitor** — quarterly review; escalate if drift |
| 13 – 19 | **Treat in current sprint** |
| ≥ 20 | **Treat immediately** — formal exception (CISO + legal sign-off) to defer >30 days |

**Likelihood anchors:** 1 theoretical · 2 rare · 3 possible · 4 likely · 5 near-certain
**Impact anchors:** 1 negligible · 2 minor · 3 moderate (PHI <10) · 4 major (PHI ≥10, FDA/OCR) · 5 catastrophic (patient safety / mass breach)

## Tier 1 — inherent ≥ 20 (immediate treatment)

| ID | Title | Inherent | Residual | Treatment | Controls planned | Owner | Target |
|---|---|:-:|:-:|---|---|---|---|
| R-001 | Source-code tampering — repo not under version control | 25 | 25 | mitigate | SDLC-001, SDLC-002, SDLC-005, SDLC-007 | platform-engineering | 2026-06-30 |
| R-002 | Unauthorized kernel-admin access via stolen credential | 20 | 16 | mitigate | AC-002, AC-005 | security-engineering | 2026-09-30 |
| R-003 | Supply-chain compromise of Rust dependency | 20 | 16 | mitigate | SDLC-003, SDLC-004, SDLC-005 | platform-engineering | 2026-06-30 |
| R-004 | DICOM parser memory corruption → ACE | 20 | 8 | mitigate | FUZZ-001 | security-engineering | 2026-09-30 |
| R-005 | MicroPython sandbox escape → kernel compromise | 20 | 12 | mitigate | SBX-001, FUZZ-001 | security-engineering | 2026-09-30 |
| R-007 | AES key compromise via memory dump (no HSM, no FDE) | 20 | 16 | mitigate | CR-006, DP-001, KEY-002 | security-engineering | 2026-12-31 |
| R-010 | Patient-safety harm from unpatched CVE in deployed fleet | 20 | 20 | mitigate | UPD-001, EVD-001 | security-engineering | 2026-12-31 |
| R-012 | Incident response missing — MTTR exceeds HIPAA 60-day clock | 20 | 20 | **deferred SP-1** | (org-level) | deferred | deferred |

## Tier 2 — inherent 13 – 19 (treat in current sprint)

| ID | Title | Inherent | Residual | Treatment | Controls planned | Owner | Target |
|---|---|:-:|:-:|---|---|---|---|
| R-013 | Social engineering succeeds — no employee security training | 16 | 16 | **deferred SP-1** | (org-level) | deferred | deferred |
| R-014 | Vendor without security review introduces supply risk | 16 | 16 | **deferred SP-1** | (org-level) | deferred | deferred |
| R-026 | Secrets accidentally committed to repo (when repo lands) | 16 | 16 | mitigate | SDLC-007 | platform-engineering | 2026-Q2 |
| R-008 | Audit log tampering by privileged insider | 15 | 12 | mitigate | LOG-003, LOG-005 | security-engineering | 2026-09-30 |
| R-009 | RNG failure → predictable nonces | 15 | 12 | mitigate | RNG-002 | security-engineering | 2026-09-30 |
| R-011 | Insider exfiltrates PHI via unaudited Python script | 15 | 12 | mitigate | DP-002, SBX-001 | security-engineering | 2026-12-31 |
| R-015 | Loss of cryptographic root of trust — no key ceremony | 15 | 15 | mitigate | CR-006 | security-engineering | 2026-12-31 |
| R-016 | Adversarial ML attack on medical imaging pipeline | 15 | 12 | mitigate | (forward-looking) | security-engineering | 2027-Q1 |
| R-033 | FDA premarket cybersecurity submission gap | 15 | 9 | mitigate | CR-007, SOUP-001, PMS-001, VDP-001, CLASS-001, ANOM-001, SLM-001, SLM-002 | regulatory | 2026-Q4 |

## Tier 3 — inherent 7 – 12 (monitor)

| ID | Title | Inherent | Residual | Status |
|---|---|:-:|:-:|---|
| R-006 | Webhook URL SSRF / cleartext fallback | 12 | 6 | accepted (residual within threshold) |
| R-023 | Stale SOUP / outdated dependencies introduce known CVEs | 12 | 10 | monitor — SDLC-004 + SOUP-001 in flight |
| R-024 | Inadequate code coverage hides defects | 12 | 8 | open — SDLC-006 + SLM-001 in flight |
| R-025 | GDPR / 27701 data-subject-rights non-compliance | 12 | 12 | open — PRIV-001 + PRIV-002 |
| R-027 | Cleartext PHI in logs or debug output | 12 | 8 | open — DP-002 |
| R-030 | BAA missing for processor/sub-processor | 12 | 7 | deferred SP-1 |
| R-031 | Multi-tenant data leakage (forward-looking) | 10 | 5 | monitor; revisit if multi-tenant becomes requirement |
| R-022 | Audit log buffer overflow under burst load | 9 | 5 | monitor — LOG-003 closes |
| R-017 | HL7/FHIR parser DoS via malformed payloads | 9 | 4 | monitor — adds to FUZZ-001 scope |
| R-021 | Webhook payload encryption disabled in non-HIPAA mode | 8 | 3 | monitor — deployment guidance |
| R-018 | Path-traversal in filesystem FFI | 8 | 2 | monitor — closed by Group I; regression tests |
| R-020 | Unauthorized webhook config modification | 8 | 2 | closed by Group F |
| R-034 | ISO 27001 SoA missing or inconsistent | 12 | 10 | open — generate from UCF + migrate to 2022 numbering |
| R-035 | Quantum-vulnerable asymmetric cryptography — harvest-now-decrypt-later and forge-later | 10 | 5 | open — PQC-1 SSH and PQC-3 TLS hybrids are default-on; since 2026-12-03 OTA refuses MF1 and requires hybrid NXOTAMF2, and RK3588 skeleton image recipes default to hybrid v3 verified boot (lab-only, board-verification pending); explicit N-1 migration overrides remain; config / pins / manifests / attestation and SSH/TLS identity authentication remain classical (4c–4d) per CRYPTO_MODULE_STATEMENT.md §8 |
| R-036 | External header device misbehaves, or an app writes the wrong device on a hardware bus | 12 | 4 | open — HWB-001: kernel-owned buses closed to every app/console path, header buses off until operator enable, autonomy-tier gate, audit rows; header pin mapping and SPI4 CS0 board-verify pending; MicroPython globals persist across executions (agent-planted state can run with operator origin) |
| R-032 | Webhook replay attack | 6 | 3 | monitor (when inbound webhooks added) |

## Tier 4 — inherent ≤ 6 (accept / closed)

| ID | Title | Inherent | Residual | Status |
|---|---|:-:|:-:|---|
| R-019 | WiFi credential exposure via memory or logs | 6 | 2 | closed by Group G |
| R-028 | Use of unsafe Rust without justification | 6 | 2 | closed by Group G |
| R-029 | TOCTOU on user_id in permission check | 6 | 2 | closed by Group F |

## Risk treatment plan summary

**Risks closed by readiness program (SP-0/2/3/4):**

| Sub-project | Closes risks |
|---|---|
| SP-0 | R-001, R-003, R-026 fully; R-023, R-024 partly |
| SP-2 | R-002, R-004, R-005, R-007, R-008, R-009, R-010, R-011, R-015, R-016, R-027, R-036 |
| SP-3 | R-022 (offsite spill); R-010 fleet-attestation evidence |
| SP-4 | R-025, R-033, R-034 |

**Risks deferred to SP-1 (organizational ISMS bootstrap):**

R-012 (incident response), R-013 (training), R-014 (vendor risk), R-030 (BAA tracking).

**Risks accepted:**

R-006 (webhook SSRF — residual 6, within threshold), R-031 (multi-tenant — forward-looking).

**Risks closed:**

R-019, R-020, R-028, R-029 (closed by Groups F/G/I).

## Patient-safety risks (ISO 14971 integration per IEC 81001-5-1 §4.6)

The following risks have a credible patient-safety pathway and must be cross-listed in the ISO
14971 risk file (planned: `docs/compliance/RISK_FILE_14971.md`):

| ID | Title | Patient-safety pathway |
|---|---|---|
| R-004 | DICOM parser memory corruption | False imaging output → misdiagnosis |
| R-005 | MicroPython sandbox escape | Arbitrary kernel control → false output, denial of care |
| R-010 | Unpatched CVE in deployed fleet | Loss of control during clinical use |
| R-016 | Adversarial ML attack | Misdiagnosis from manipulated imaging analysis |
| R-024 | Inadequate code coverage | Latent defect in clinical code path |

## Risk register operations

**Cadence:**
- Quarterly full review (next: 2026-08-06)
- Per-release delta review against threat model (THM-001)
- Ad-hoc when a new threat library entry, CVE, or incident surfaces a new risk

**Adding a risk:** append to `risks.yaml` with the schema in `meta.scoring`. Re-generate this view
via `tools/compliance/ucf_export.py --risks` (planned in SP-3).

**Closing a risk:** set `status: closed` and add a `closed_at` + `closed_by` field. Never delete
(audit history matters).

**Risk acceptance with residual ≥ 7:** requires written acceptance with executive signature; record
the rationale + acceptance date in the YAML record.

## References

- UCF: `docs/compliance/UCF.md`, `docs/compliance/UCF_CONTROLS.yaml`
- Readiness assessment: `docs/compliance/READINESS_ASSESSMENT.md`
- Threat model (existing, to refresh): `COMPLIANCE_THREAT_MODEL.md`, `docs/security/THREAT_MODEL_REFRESH.md`
- Design spec: `docs/superpowers/specs/2026-05-06-compliance-readiness-design.md`
