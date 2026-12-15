# SP-2 / SP-3 / SP-4 — Readiness Completion Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task.

**Goal:** Complete the remaining ~75% of the readiness program (SP-2 OS hardening, SP-3 continuous monitoring, SP-4 medical-device documentation) such that NexusAI OS + its compliance documentation are auditor-ready for SOC2 Type 2 and the ISO standards stack.

**Scope reality:** SP-2 deep items (FDE, verified boot, TPM/TBB key wrap, signed OTA channel) require hardware-target selection decisions that belong in product planning, not in this code-execution plan. Those become "engineering-ready specs with hardware decision points called out" — implementation lands once the hardware target is picked. Everything else is implementable here.

**Tech Stack:** Rust 1.x (no_std + std for tests), Python 3.11+ (compliance tooling, monitoring scripts), MicroPython sandbox (capability layer), GitHub Actions, cosign, RustCrypto.

**Branch:** `feat/sp2-sp3-sp4-readiness-completion`. Base: `82311ce` on `main`.

---

## Sub-project structure

This plan covers three sub-projects in one document because they touch many of the same files (UCF YAML, risks YAML, generated cross-walks). They will be sequenced in three batches with batch-end commits/tags so the work remains coherent.

### Batch A — SP-4 (medical device documentation) — fully completable

Write the documentation work products required by IEC 62304, ISO 14971, IEC 81001-5-1, and FDA 2023 cybersecurity premarket guidance. All deliverables are doc artifacts; no kernel code changes.

| # | Task | UCF control | Output file(s) |
|---|---|---|---|
| A1 | IEC 62304 software safety classification declaration | CLASS-001 | `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md` |
| A2 | SOUP register auto-generated from SBOM | SOUP-001 | `docs/compliance/SOUP_REGISTER.md` + `tools/compliance/generate_soup.py` |
| A3 | Anomaly resolution log scaffold + per-release process | ANOM-001 | `docs/compliance/ANOMALY_LOG.md` + RFC template addition |
| A4 | ISO 14971 risk file (medical-device patient-safety risk) | SLM-002 | `docs/compliance/RISK_FILE_14971.md` |
| A5 | Post-market surveillance plan | PMS-001 | `docs/compliance/POST_MARKET_SURVEILLANCE.md` |
| A6 | Coordinated vulnerability disclosure policy (full) | VDP-001 | `docs/compliance/VULN_DISCLOSURE.md` + extend `SECURITY.md` |
| A7 | Cryptographic module statement (FIPS 140-3 designation/rationale) | CR-007 | `docs/compliance/CRYPTO_MODULE_STATEMENT.md` |
| A8 | DPIA process + template | PRIV-001 | `docs/compliance/DPIA_TEMPLATE.md` + PR template addition (already in PR template from SP-0) |
| A9 | Privacy notice + data subject rights handling | PRIV-002 | `docs/compliance/PRIVACY_NOTICE.md` + `docs/compliance/DSR_HANDLING.md` |
| A10 | Threat model refresh per release (consolidate 2 existing docs) | THM-001 | merge `docs/compliance/COMPLIANCE_THREAT_MODEL.md` + `docs/security/THREAT_MODEL_REFRESH.md` → `docs/compliance/THREAT_MODEL.md`; add MITRE ATT&CK + ATLAS coverage |
| A11 | IEC 27001 Statement of Applicability (auto-generated) | (extends RM-001) | `docs/compliance/ISO27001_SOA.md` (extend `tools/compliance/ucf_export.py`) |
| A12 | Update UCF + risks YAML to flip SP-4 controls implemented | (UCF maintenance) | `docs/compliance/UCF_CONTROLS.yaml`, `risks.yaml` updates |

### Batch B — SP-3 (continuous monitoring + evidence emission) — substantially completable

Build the tooling that emits compliance evidence continuously. Mostly scripting + small Rust modules; no kernel-level platform integration required.

| # | Task | UCF control | Output file(s) |
|---|---|---|---|
| B1 | Centralized log aggregation shipper (config + reference Loki/Elastic stub) | MON-001 | `docs/compliance/SIEM_ALERT_RULES.md` + `tools/compliance/log_shipper.py` (sample) |
| B2 | Log retention policy enforcement (storage lifecycle doc + CI check) | LOG-005 | `docs/compliance/LOG_RETENTION_POLICY.md` + `.github/workflows/log-retention-check.yml` |
| B3 | Quarterly access review tooling (script + attestation template) | AC-003 | `tools/compliance/access_review.py` + `docs/compliance/access_reviews/TEMPLATE.md` |
| B4 | Continuous-control evidence emission API (Rust module skeleton + format spec) | EVD-001 | `src/kernel/compliance/mod.rs` + `runtime.rs` + `collector.rs` + `docs/compliance/EVIDENCE_FORMAT.md` |
| B5 | Customer-inheritance attestation generator (spec only — full implementation is SP-7) | EVD-002 | `docs/compliance/INHERITANCE_API_SPEC.md` |

### Batch C — SP-2 (OS technical hardening) — quick wins implemented; deep items as engineering specs

Implement the SP-2 controls that don't require hardware-target selection. Produce engineering-ready specs (with hardware decision points called out) for the deep items.

| # | Task | UCF control | Implementation status |
|---|---|---|---|
| C1 | Session timeout for admin sessions | AC-005 | **Implement**: `src/kernel/auth/session.rs` (15 min idle, 12 hr absolute) + tests |
| C2 | RNG SP 800-90B entropy health monitor + DRBG fallback | RNG-002 | **Implement**: `src/kernel/rng/health.rs` + tests |
| C3 | Tamper-evident audit log hash chain | LOG-003 | **Implement**: extend `src/kernel/audit.rs` with prev_hash + verifier + tests |
| C4 | Capability sandbox skeleton for MicroPython | SBX-001 | **Implement**: `src/kernel/sandbox/mod.rs` foundation (capability list + permission check; full syscall filter is SP-2 follow-up) |
| C5 | Fuzz harnesses for DICOM, FHIR, HL7, webhook URL parsers | FUZZ-001 | **Implement**: `fuzz/` directory with cargo-fuzz harnesses |
| C6 | Default-deny network policy module | NET-001 | **Implement**: `src/kernel/net/policy.rs` + tests |
| C7 | Data classification + DLP foundation for Python FFI | DP-002 | **Implement**: tagged buffer type in `src/kernel/data_class.rs` + `src/kernel/python.rs` egress check |
| C8 | MFA — WebAuthn + TOTP for admin auth | AC-002 | **Implement skeleton**: `src/kernel/auth/mfa.rs` (TOTP only initially; WebAuthn requires WebAuthn library decision — produce spec) |
| C9 | Hardware-backed key wrap (TPM 2.0 / ARM TrustZone TBB / Apple SE) | CR-006 | **Spec only**: `docs/compliance/specs/SP2-CR006-key-wrap.md` — hardware decision document |
| C10 | Verified / measured boot | BOOT-001 | **Spec only**: `docs/compliance/specs/SP2-BOOT001-verified-boot.md` |
| C11 | Full-disk encryption | DP-001 | **Spec only**: `docs/compliance/specs/SP2-DP001-fde.md` |
| C12 | Signed OS update channel + A/B partitions | UPD-001 | **Spec only**: `docs/compliance/specs/SP2-UPD001-signed-ota.md` |
| C13 | Key ceremony + recovery procedure | KEY-002 | **Spec only**: `docs/compliance/KEY_CEREMONY.md` (procedural doc, ready for first ceremony when keys are generated) |

### Batch D — Final integration

| # | Task | Output |
|---|---|---|
| D1 | Update UCF + risks YAML to reflect all batch outcomes | YAML updates |
| D2 | Regenerate cross-walks via `tools/compliance/ucf_export.py --emit` | 7 framework MD files + traceability CSV + treatment plan + new SoA |
| D3 | Update READINESS_ASSESSMENT.md with new heatmap and remaining gaps | docs |
| D4 | Final code-review + security-review on full diff | reports |
| D5 | Tag `v0.2.0-sp234-readiness` and merge to main | git |

---

## Execution constraints

- Per-task: single subagent dispatch; bundle related files where natural (e.g., A1+A2 if dependent).
- Skip per-task spec/quality reviews to maintain pace; rely on a final code-reviewer pass on the entire branch.
- All commits must include framework citations and reference the UCF control they advance.
- No kernel code change without test coverage. Every new Rust module gets unit tests in the same commit.
- Do NOT touch existing kernel security code (`crypto.rs`, `audit.rs`, `rbac.rs`) beyond minimal additive changes (e.g., LOG-003 extends `audit.rs` with hash-chain field; SBX-001 adds new module without changing existing python.rs except for capability check call).
- Do NOT enable strict clippy / `RUSTFLAGS=-D warnings` — the cleanup is a parallel workstream documented in SP-0.

---

## What this plan does NOT cover

- SP-1 (organizational ISMS bootstrap): HR policies, training, vendor management, incident response runbooks, BCP/DR. Deferred per scope clarification (org-level, not OS-level).
- SP-5 / SP-6 (audit-firm engagement, ISO certification body engagement): out of readiness scope.
- SP-7 (Compliance-as-a-Platform product): documented in EVD-002 spec; full implementation is its own product workstream.
- SP-2 deep items (CR-006, BOOT-001, DP-001, UPD-001): produce engineering-ready specs only; implementation requires hardware-target selection that's a product decision.

---

## Acceptance criteria

- All Batch A tasks complete (12/12)
- All Batch B tasks complete (5/5) at scaffold + spec level
- Batch C: tasks C1–C7 implemented with tests; tasks C8–C13 produced as specs with hardware decision points called out
- Batch D: UCF/risks updated, cross-walks regenerated, readiness assessment updated, code+security review clean, tag created
- After this plan: ~85% of the readiness program complete; remaining 15% is hardware-dependent SP-2 work + SP-1 org bootstrap
